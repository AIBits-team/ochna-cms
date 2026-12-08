//! Authentication and authorisation for Ochna CMS.
//!
//! * [`migrate`]: this crate's own, idempotent migrations.
//! * [`AuthService`]: users, roles, permissions, login, refresh-token rotation,
//!   API tokens, bearer verification, bootstrap.
//! * [`PolicyEngine`]: the in-memory policy evaluator (`resolve`).
//! * [`Accountability`]: who is calling (user, agent or anonymous), with the
//!   agent's [`AutonomyLevel`].
//! * Agents (ADR-010): [`AuthService::create_agent`] and friends, agent tokens.
//!
//! See the README for the data model and token lifecycle.

mod accountability;
mod agents;
mod approval;
mod budget;
mod config;
mod error;
mod migrate;
mod models;
mod password;
mod policy;
mod secret;
mod service;
mod session;
mod sessions;
mod throttle;
mod tokens;

pub use accountability::{Accountability, Actor, AgentCap, AutonomyLevel};
pub use approval::ApprovalLevel;
pub use budget::{AgentUsage, Budget, BudgetOutcome, BudgetUse, next_reset};
pub use config::AuthConfig;
pub use error::{AuthError, Result};
pub use migrate::{STEPS as MIGRATION_STEPS, Step as MigrationStep, checksum, migrate};
pub use models::{
    ADMIN_ROLE_NAME, Agent, AgentStatus, AgentTokenInfo, AgentUpdate, ApiTokenInfo,
    BootstrapOutcome, CreatedAgentToken, CreatedApiToken, NewAgent, NewRole, NewUser,
    PUBLIC_ROLE_NAME, PermissionInput, Role, RoleUpdate, TokenPair, User, UserStatus, UserUpdate,
};
pub use password::{
    MAX_PASSWORD_LEN, MIN_PASSWORD_LEN, PasswordParams, PasswordService, normalize_email,
    validate_password,
};
pub use policy::{
    Action, ListenerHandle, NOTIFY_CHANNEL, PermissionRecord, PolicyEngine, PolicySnapshot,
    ResolvedPermission, intersect,
};
pub use secret::SecretString;
pub use service::AuthService;
pub use session::{RefreshDecision, RefreshState, evaluate_refresh};
pub use sessions::bearer_from_header;
pub use throttle::{LoginLimiter, MemoryLoginThrottle, NoLimit, ThrottleConfig};
pub use tokens::{
    AGENT_TOKEN_PREFIX, API_TOKEN_PREFIX, AccessClaims, JwtCodec, MIN_JWT_SECRET_BYTES,
    REFRESH_TOKEN_PREFIX,
};
