//! Isolated Chromium browser management and CDP client for Zeal.

pub mod cdp;
pub mod detect;
pub mod host;
pub mod launch;
pub mod logs;
pub mod manager;
pub mod page;
pub mod snapshot;
pub mod url_policy;

/// Errors returned by `zeal-browser` operations.
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error("no supported browser was found")]
    NotFound,
    #[error("browser could not start: {0}")]
    Launch(String),
    #[error("browser stopped")]
    Closed,
    #[error("browser did not answer in time")]
    Timeout,
    #[error("{0}")]
    Refused(String),
    #[error("the page changed; take a new snapshot")]
    PageChanged,
    #[error("the user has control of the browser")]
    TakenOver,
    #[error("browser error: {0}")]
    Cdp(String),
}
