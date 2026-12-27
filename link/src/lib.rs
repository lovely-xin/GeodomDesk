mod agent;
mod bridge;
mod identity;
mod ipc;
mod listener;
mod mapping;
mod native;
mod state;
mod store;
#[cfg(test)]
mod tests;
mod transport;
mod view;
pub use agent::error;
pub use ipc::cli;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
