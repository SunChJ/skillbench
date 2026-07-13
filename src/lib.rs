pub mod analysis;
pub mod cli;
pub mod codex;
pub mod comparison;
pub mod metrics;
pub mod prices;
pub mod runner;
pub mod state;
pub mod store;
pub mod util;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;

pub fn error(message: impl Into<String>) -> Error {
    std::io::Error::other(message.into()).into()
}
