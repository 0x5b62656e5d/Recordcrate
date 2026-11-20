pub mod handler;
pub mod logging;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
