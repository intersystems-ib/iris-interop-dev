pub mod connection;
pub mod csp_session;
pub mod discovery;
pub mod user_agent;
pub mod vscode_config;
pub mod workspace_config;

pub use connection::{DiscoverySource, IrisConnection};
pub use discovery::{discover_iris, probe_atelier};
