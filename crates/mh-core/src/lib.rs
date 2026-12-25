//! Configuration, the ownership table, project discovery and agent identity.
//!
//! The ownership table is the one place that says which tool owns a
//! feature that several tools implement. Each backend's `*_DISABLE`
//! environment value is computed from it (plus the backend's own extra
//! trims), so a decision is written once.

pub mod agents_md;
pub mod config;
pub mod contract;
pub mod faults;
pub mod git_exec;
pub mod host_profile;
pub mod identity;
pub mod inbox;
pub mod offered;
pub mod project;
pub mod redact;
pub mod root_guard;
pub mod storage;
pub mod suite_bin;
pub mod text;
pub mod usage;
pub mod velum;

pub use config::{
    BackendSpec, Config, NegativeTrigger, Ownership, ReadySpec, Route, SectionSpec, StorageSpec,
    StoreSpec, Templates, Trim, BASE_ENV, COUNCIL_TEMPLATES, CURATED_LISTED_TOOLS, KNOWN_KINDS,
};
pub use contract::{
    council_rollup, CriticBlockingScope, HealthState, ToolLedgerEntry, ToolStatus,
    VerificationContract,
};
pub use host_profile::{
    is_lead_only_tool, is_subagent_env, is_subagent_env_in, HostKind, HostProfile,
};
