//! SQLite persistence matching `data/studio.db` schema verbatim.

pub mod agent_roles;
pub mod character_memory;
pub mod error;
pub mod mode_b_store;
pub mod repo;
pub mod schema;

pub use agent_roles::{
    allowed_successor, check_optional_role, next_role, require_role, validate_role, AgentRole,
    QC_ROUTE_ROLES, ROLE_ORDER,
};
pub use character_memory::TARGET_ROSTER_SIZE;
pub use error::{DbError, DbResult};
pub use mode_b_store::EpisodePackageInput;
pub use repo::StudioRepository;
pub use schema::{APP_INDEXES, APP_TABLES};
