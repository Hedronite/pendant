//! Pendant's phone app: an nsh shell over the bridge.
//!
//! - [`App`] is the root `nsh.json` names. It holds the navigation stack.
//! - [`net`] talks to the bridge (nsh `fetch`, and the WebSocket envelope).
//! - [`agents`] holds the screens, and [`theme`] the colours.
//! - The notes store and its Lapis link are built on host, iOS, and Android,
//!   re-exporting `pendant_app::{Config, Store, keystore}`.

pub mod agents;
pub mod net;
pub mod notes;
pub mod terminal;
pub mod theme;
pub mod tools;

#[path = "platform/d1.rs"]
mod d1;
/// The D1 folder probe (G3): the phone's folder picker and what it gives.
#[path = "platform/folders.rs"]
pub mod folders;

/// Device signing key backed by the platform keystore.
#[path = "platform/keystore.rs"]
pub mod keystore;

/// Pure vault-mirror path sanitization and delta-sync planning.
#[path = "notes/mirror.rs"]
pub mod mirror;

#[path = "notes/store.rs"]
mod store;
pub use store::*;

use nsh_base::nav_stack;
use nsh_core::prelude::*;

/// The app's UI set. `nsh package` registers it in the runner.
#[native_module("pendant/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

/// A page on the navigation stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// The agent list: the bottom page.
    Agents,
    /// One agent, by the id the bridge gives it.
    Agent(String),
    /// Blocked and done events.
    Inbox,
    /// Pairing: the payload when a `pendant://pair` link brought one, else
    /// the screen asks for it to be pasted. `Payload` never prints itself.
    Pair(Option<net::pair::Payload>),
    /// The D1 folder probe (`pendant://d1`).
    D1,
    /// Read-only native terminal view for a watched pane.
    Terminal(String),
    /// Offline deterministic ANSI flood benchmark (`pendant://terminal-bench`).
    TerminalBench,
    /// Deterministic offline interactive echo smoke (`pendant://terminal-echo`).
    TerminalEcho,
    /// Offline native Notes home (`pendant://notes`).
    Notes,
    /// Offline note reader for one vault-relative Markdown path.
    Note(String),
    /// Non-overwriting Quick Capture (`pendant://notes/capture`).
    NoteCapture,
    /// Deterministic synthetic 28-note fixture smoke mode (`PENDANT_START=notes-fixture`).
    NotesFixture,
    /// Read-only Hedronaut Tools tab (`pendant://tools`).
    Tools,
    /// Deterministic offline Tools fixture smoke (`pendant://tools-fixture`).
    ToolsFixture,
}

impl Route {
    /// The page's key on the stack. Unique for each route.
    pub fn key(&self) -> String {
        match self {
            Self::Agents => "agents".to_owned(),
            Self::Agent(id) => format!("agent:{id}"),
            Self::Inbox => "inbox".to_owned(),
            // One pairing page, whatever brought it: the key never holds
            // the payload.
            Self::Pair(_) => "pair".to_owned(),
            Self::D1 => "d1".to_owned(),
            Self::Terminal(pane) => format!("terminal:{pane}"),
            Self::TerminalBench => "terminal-bench".to_owned(),
            Self::TerminalEcho => "terminal-echo".to_owned(),
            other => notes_key(other),
        }
    }
}

fn notes_key(route: &Route) -> String {
    match route {
        Route::Notes => "notes".to_owned(),
        Route::Note(path) => format!("note:{path}"),
        Route::NoteCapture => "note-capture".to_owned(),
        Route::NotesFixture => "notes-fixture".to_owned(),
        other => tools_key(other),
    }
}

fn tools_key(route: &Route) -> String {
    match route {
        Route::Tools => "tools".to_owned(),
        Route::ToolsFixture => "tools-fixture".to_owned(),
        _ => "agents".to_owned(),
    }
}

/// What a screen uses to move: push a page, or go back one.
#[derive(Clone, Copy)]
pub struct Nav {
    routes: Signal<Vec<Route>>,
}

impl Nav {
    pub fn push(&self, route: Route) {
        self.routes.update(|routes| {
            // A page already on the stack is not stacked twice.
            if let Some(at) = routes.iter().position(|open| open == &route) {
                routes.truncate(at + 1);
            } else {
                routes.push(route);
            }
        });
    }

    /// Back one page; the agent list always stays.
    pub fn back(&self) {
        self.routes.update(|routes| {
            if routes.len() > 1 {
                routes.pop();
            }
        });
    }

    pub fn depth(&self) -> usize {
        self.routes.with(Vec::len)
    }
}

/// The bridge this build talks to (`PENDANT_BRIDGE_URL` at build time).
pub fn bridge() -> Result<net::Bridge, net::ConfigError> {
    net::Bridge::from_build()
}

/// The variable naming a page to open over the list at launch.
pub const START_VAR: &str = "PENDANT_START";

fn parse_start_route(raw: &str) -> Option<Route> {
    match raw.trim() {
        "inbox" => Some(Route::Inbox),
        "pair" => Some(Route::Pair(None)),
        "d1" => Some(Route::D1),
        other => parse_terminal_start(other)
            .or_else(|| parse_notes_start(other))
            .or_else(|| parse_prefixed_start(other)),
    }
}

fn parse_terminal_start(raw: &str) -> Option<Route> {
    match raw {
        "terminal-bench" => Some(Route::TerminalBench),
        "terminal-echo" => Some(Route::TerminalEcho),
        _ => None,
    }
}

fn parse_notes_start(raw: &str) -> Option<Route> {
    match raw {
        "notes" => Some(Route::Notes),
        "notes-capture" => Some(Route::NoteCapture),
        "notes-fixture" => Some(Route::NotesFixture),
        "tools" => Some(Route::Tools),
        "tools-fixture" => Some(Route::ToolsFixture),
        _ => None,
    }
}

fn parse_prefixed_start(other: &str) -> Option<Route> {
    other
        .strip_prefix("agent:")
        .filter(|id| !id.is_empty())
        .map(|id| Route::Agent(id.to_owned()))
        .or_else(|| {
            other
                .strip_prefix("terminal:")
                .filter(|id| !id.is_empty())
                .map(|pane| Route::Terminal(pane.to_owned()))
        })
}

/// The stack at launch: the agent list, plus the page `start` names
/// (`inbox` or `agent:<id>`), read from [`START_VAR`] at run time. A
/// simulator launch passes it as `SIMCTL_CHILD_PENDANT_START`, so a check
/// can open a page without taps. Anything else opens the list alone.
pub fn start_routes(start: Option<&str>) -> Vec<Route> {
    let mut routes = vec![Route::Agents];
    if let Some(route) = start.and_then(parse_start_route) {
        routes.push(route);
    }
    routes
}

/// The URL scheme the app claims (`nsh.json` `schemes`).
pub const SCHEME: &str = "pendant";

/// The payload in a `pendant://pair?code=<payload>` link, percent-decoded
/// and checked. Anything else is `None`.
pub fn pair_link(url: &str) -> Option<net::pair::Payload> {
    let query = url.trim().strip_prefix("pendant://pair?")?;
    let code = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("code="))?;
    net::pair::Payload::parse(&percent_decode(code)?).ok()
}

/// `%XX` decoding for a link's query value; `None` for a broken escape.
fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(at + 1..at + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                at += 3;
            }
            byte => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Whether `url` is the D1 probe link, `pendant://d1`.
pub fn is_d1_link(url: &str) -> bool {
    url.strip_prefix(SCHEME)
        .and_then(|rest| rest.strip_prefix("://"))
        .is_some_and(|rest| rest.trim_end_matches('/') == "d1")
}

/// Whether `url` is the offline terminal benchmark link, `pendant://terminal-bench`.
pub fn is_terminal_bench_link(url: &str) -> bool {
    url.strip_prefix(SCHEME)
        .and_then(|rest| rest.strip_prefix("://"))
        .is_some_and(|rest| rest.trim_end_matches('/') == "terminal-bench")
}

/// Whether `url` is the offline terminal echo smoke link, `pendant://terminal-echo`.
pub fn is_terminal_echo_link(url: &str) -> bool {
    url.strip_prefix(SCHEME)
        .and_then(|rest| rest.strip_prefix("://"))
        .is_some_and(|rest| rest.trim_end_matches('/') == "terminal-echo")
}

/// Parses a `pendant://terminal/<pane>` deep link.
pub fn terminal_link(url: &str) -> Option<String> {
    url.strip_prefix(SCHEME)?
        .strip_prefix("://terminal/")?
        .trim_end_matches('/')
        .strip_prefix("")
        .filter(|pane| !pane.is_empty())
        .map(str::to_owned)
}

fn route_for_link(url: &str) -> Option<Route> {
    if let Some(payload) = pair_link(url) {
        return Some(Route::Pair(Some(payload)));
    }
    if is_d1_link(url) {
        return Some(Route::D1);
    }
    if is_terminal_bench_link(url) {
        return Some(Route::TerminalBench);
    }
    if is_terminal_echo_link(url) {
        return Some(Route::TerminalEcho);
    }
    tools_link(url)
        .or_else(|| notes_link(url))
        .or_else(|| terminal_link(url).map(Route::Terminal))
}

/// Parses `pendant://tools` and `pendant://tools-fixture` deep links.
pub fn tools_link(url: &str) -> Option<Route> {
    let rest = url
        .strip_prefix(SCHEME)?
        .strip_prefix("://")?
        .trim_end_matches('/');
    match rest {
        "tools" => Some(Route::Tools),
        "tools-fixture" => Some(Route::ToolsFixture),
        _ => None,
    }
}

/// Parses `pendant://notes` and `pendant://notes/capture` deep links.
pub fn notes_link(url: &str) -> Option<Route> {
    let rest = url
        .strip_prefix(SCHEME)?
        .strip_prefix("://")?
        .trim_end_matches('/');
    match rest {
        "notes" => Some(Route::Notes),
        "notes/capture" => Some(Route::NoteCapture),
        _ => None,
    }
}

fn handle_link(routes: Signal<Vec<Route>>, url: &str) {
    if let Some(route) = route_for_link(url) {
        net::live::trace(&format!("link: {}", route.key()));
        Nav { routes }.push(route);
    } else {
        net::live::trace("link: ignored");
    }
}

fn spawn_link_listener(routes: Signal<Vec<Route>>) {
    spawn(async move {
        loop {
            let url = next_url_scheme_open().await;
            handle_link(routes, &url);
        }
    });
}

fn open_feature_page(nav: Nav, route: Route) -> NavPage {
    if matches!(route, Route::Tools | Route::ToolsFixture) {
        return tools::open_tools_page(&route);
    }
    notes::open_notes_page(nav, route)
}

/// The root component.
#[component]
pub fn App() -> impl IntoElement {
    // The live link: snapshot and inbox polling, and the WebSocket worker.
    // Screens read it with `net::live::live()`.
    net::live::start();
    let start = std::env::var(START_VAR).ok();
    let routes = signal(start_routes(start.as_deref()));
    // Links that open the app: `pendant://pair?code=<payload>` opens the
    // pairing page with the payload. Other links are ignored.
    spawn_link_listener(routes);
    let nav = Nav { routes };
    nav_stack().flex_1().child(each(
        move || routes.get(),
        |route: &Route| route.key(),
        move |route, index| {
            let page = match route.get_untracked() {
                Route::Agents => agents::list(nav),
                Route::Agent(id) => agents::detail(nav, id),
                Route::Inbox => agents::inbox(nav),
                Route::Pair(payload) => agents::pairing(nav, payload),
                Route::D1 => d1::d1(nav),
                route @ (Route::Terminal(_) | Route::TerminalBench | Route::TerminalEcho) => {
                    terminal::open_terminal_page(route)
                }
                other => open_feature_page(nav, other),
            };
            // The user went back natively (swipe, Android back): drop the
            // page and any above it.
            page.on_dismiss(move || {
                let at = index.get_untracked().max(1);
                net::live::trace(&format!("dismissed page {at}"));
                routes.update(|r| r.truncate(at));
            })
        },
    ))
}

#[cfg(test)]
mod d1_link_tests {
    use super::is_d1_link;

    #[test]
    fn only_the_d1_link_opens_the_probe() {
        assert!(is_d1_link("pendant://d1"));
        assert!(is_d1_link("pendant://d1/"));
        for no in [
            "pendant://d1x",
            "pendant://pair?code=x",
            "other://d1",
            "pendant:d1",
            "d1",
        ] {
            assert!(!is_d1_link(no), "{no}");
        }
    }
}

#[cfg(test)]
mod start_tests {
    use super::{start_routes, Route};

    #[test]
    fn the_start_variable_opens_one_page_over_the_list() {
        assert_eq!(start_routes(None), [Route::Agents]);
        assert_eq!(start_routes(Some("inbox")), [Route::Agents, Route::Inbox]);
        assert_eq!(
            start_routes(Some("agent:w1:p2")),
            [Route::Agents, Route::Agent("w1:p2".into())]
        );
        assert_eq!(
            start_routes(Some("pair")),
            [Route::Agents, Route::Pair(None)]
        );
        assert_eq!(start_routes(Some("d1")), [Route::Agents, Route::D1]);
        for ignored in ["", "agent:", "agents", "settings", "agent"] {
            assert_eq!(start_routes(Some(ignored)), [Route::Agents], "{ignored}");
        }
    }
}

#[cfg(test)]
mod link_tests {
    use super::{pair_link, Route};

    const NONCE: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn a_pair_link_carries_the_payload() {
        let plain = format!("pendant://pair?code=pendant-pair:v1:{NONCE}");
        let escaped = format!("pendant://pair?code=pendant-pair%3Av1%3A{NONCE}");
        let want = crate::net::pair::Payload::parse(&format!("pendant-pair:v1:{NONCE}")).unwrap();
        assert_eq!(pair_link(&plain), Some(want.clone()));
        assert_eq!(pair_link(&escaped), Some(want.clone()));
        assert_eq!(
            pair_link(&format!("pendant://pair?x=1&code=pendant-pair:v1:{NONCE}")),
            Some(want)
        );
        for bad in [
            "pendant://pair",
            "pendant://pair?code=",
            "pendant://pair?code=%zz",
            "pendant://agents?code=x",
            "https://pair?code=x",
        ] {
            assert_eq!(pair_link(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_pair_route_never_prints_or_keys_its_payload() {
        let payload =
            crate::net::pair::Payload::parse(&format!("pendant-pair:v1:{NONCE}")).unwrap();
        let route = Route::Pair(Some(payload));
        assert_eq!(route.key(), "pair");
        assert!(!format!("{route:?}").contains(NONCE));
    }
}

#[cfg(test)]
mod terminal_route_tests {
    use super::{
        is_terminal_bench_link, is_terminal_echo_link, start_routes, terminal_link, Route,
    };

    #[test]
    fn terminal_routes_keys_and_links_parse_cleanly() {
        assert_eq!(
            start_routes(Some("terminal-bench")),
            [Route::Agents, Route::TerminalBench]
        );
        assert_eq!(
            start_routes(Some("terminal:w1:p2")),
            [Route::Agents, Route::Terminal("w1:p2".into())]
        );
        assert_eq!(start_routes(Some("terminal:")), [Route::Agents]);
        assert_eq!(Route::Terminal("w1:p2".into()).key(), "terminal:w1:p2");
        assert_eq!(Route::TerminalBench.key(), "terminal-bench");
        assert!(is_terminal_bench_link("pendant://terminal-bench"));
        assert!(is_terminal_bench_link("pendant://terminal-bench/"));
        assert!(!is_terminal_bench_link("pendant://terminal-benchx"));
        assert_eq!(
            terminal_link("pendant://terminal/w1:p2"),
            Some("w1:p2".into())
        );
        assert_eq!(terminal_link("pendant://terminal/"), None);
        assert_eq!(Route::Agents.key(), "agents");
        assert_eq!(Route::Agent("w1:p1".into()).key(), "agent:w1:p1");
        assert_eq!(Route::Inbox.key(), "inbox");
        assert_eq!(Route::D1.key(), "d1");
        assert_eq!(super::route_for_link("pendant://d1"), Some(Route::D1));
        assert_eq!(
            super::route_for_link("pendant://terminal-bench"),
            Some(Route::TerminalBench)
        );
        assert_eq!(
            super::route_for_link("pendant://terminal/w1:p2"),
            Some(Route::Terminal("w1:p2".into()))
        );
        assert_eq!(super::route_for_link("https://example.com"), None);
    }

    #[test]
    fn terminal_echo_route_and_link_parse_cleanly() {
        assert_eq!(
            start_routes(Some("terminal-echo")),
            [Route::Agents, Route::TerminalEcho]
        );
        assert_eq!(Route::TerminalEcho.key(), "terminal-echo");
        assert!(is_terminal_echo_link("pendant://terminal-echo"));
        assert!(is_terminal_echo_link("pendant://terminal-echo/"));
        assert!(!is_terminal_echo_link("pendant://terminal-echox"));
        assert_eq!(
            super::route_for_link("pendant://terminal-echo"),
            Some(Route::TerminalEcho)
        );
    }
}

#[cfg(test)]
mod notes_route_tests {
    use super::{notes_link, route_for_link, start_routes, Route};

    #[test]
    fn notes_routes_keys_start_vars_and_links_parse_cleanly() {
        assert_eq!(start_routes(Some("notes")), [Route::Agents, Route::Notes]);
        assert_eq!(
            start_routes(Some("notes-fixture")),
            [Route::Agents, Route::NotesFixture]
        );
        assert_eq!(
            start_routes(Some("notes-capture")),
            [Route::Agents, Route::NoteCapture]
        );
        assert_eq!(Route::Notes.key(), "notes");
        assert_eq!(Route::Note("welcome.md".into()).key(), "note:welcome.md");
        assert_eq!(Route::NoteCapture.key(), "note-capture");
        assert_eq!(Route::NotesFixture.key(), "notes-fixture");
        assert_eq!(notes_link("pendant://notes"), Some(Route::Notes));
        assert_eq!(notes_link("pendant://notes/"), Some(Route::Notes));
        assert_eq!(
            notes_link("pendant://notes/capture"),
            Some(Route::NoteCapture)
        );
        assert_eq!(
            notes_link("pendant://notes/capture/"),
            Some(Route::NoteCapture)
        );
        assert_eq!(notes_link("pendant://notes/other"), None);
        assert_eq!(notes_link("https://notes"), None);
        assert_eq!(route_for_link("pendant://notes"), Some(Route::Notes));
        assert_eq!(
            route_for_link("pendant://notes/capture"),
            Some(Route::NoteCapture)
        );
        assert_eq!(super::notes_key(&Route::Agents), "agents");
    }
}

#[cfg(test)]
mod tools_route_tests {
    use super::{route_for_link, start_routes, tools_link, Route};

    #[test]
    fn tools_routes_keys_start_vars_and_links_parse_cleanly() {
        assert_eq!(start_routes(Some("tools")), [Route::Agents, Route::Tools]);
        assert_eq!(
            start_routes(Some("tools-fixture")),
            [Route::Agents, Route::ToolsFixture]
        );
        assert_eq!(Route::Tools.key(), "tools");
        assert_eq!(Route::ToolsFixture.key(), "tools-fixture");
        assert_eq!(super::tools_key(&Route::Agents), "agents");
        assert_eq!(tools_link("pendant://tools"), Some(Route::Tools));
        assert_eq!(tools_link("pendant://tools/"), Some(Route::Tools));
        assert_eq!(
            tools_link("pendant://tools-fixture"),
            Some(Route::ToolsFixture)
        );
        assert_eq!(tools_link("pendant://toolsx"), None);
        assert_eq!(route_for_link("pendant://tools"), Some(Route::Tools));
        assert_eq!(
            route_for_link("pendant://tools-fixture"),
            Some(Route::ToolsFixture)
        );
    }
}
