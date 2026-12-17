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
pub mod identity;
pub mod inbox;
pub mod offered;
pub mod project;
pub mod storage;
pub mod text;
pub mod usage;
pub mod velum;

pub use config::{
    BackendSpec, Config, NegativeTrigger, Ownership, ReadySpec, Route, SectionSpec, StorageSpec,
    StoreSpec, Templates, Trim, BASE_ENV, CURATED_LISTED_TOOLS, KNOWN_KINDS,
};
pub use contract::{CriticBlockingScope, ToolLedgerEntry, ToolStatus, VerificationContract};
