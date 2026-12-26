//! Offline native Notes UI (Pack 4b G3): pure view-model, state reducer,
//! deterministic synthetic fixture, and thin `nsh` pages.
//!
//! Zero network, HTTP, WebSocket, or WebView egress.

pub mod fixture;
pub mod model;
pub mod state;
pub mod view;
mod view_pages;

pub use view::open_notes_page;
