//! Opt-in native client, hosted by the same local API as Rove Desktop.
mod api;
mod application;
mod composer;
mod server;
mod session;
mod shell;
#[cfg(test)]
mod tests;
mod timeline;

pub use application::run;
