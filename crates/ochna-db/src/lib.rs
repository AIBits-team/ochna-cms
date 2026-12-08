//! Database access: pool creation and the embedded registry migrations.

pub mod pool;

pub use pool::{
    DEFAULT_ACQUIRE_TIMEOUT, DEFAULT_CONNECT_WAIT, PoolSettings, connect, connect_with,
    is_unavailable, normalize_database_url, run_migrations,
};
pub use sqlx::PgPool;
