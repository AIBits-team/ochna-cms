//! Database access: pool creation and the embedded registry migrations.

pub mod pool;

pub use pool::{connect, normalize_database_url, run_migrations};
pub use sqlx::PgPool;
