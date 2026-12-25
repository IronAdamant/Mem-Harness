//! The merged compaction brief and Claude Code / Antigravity (AGY) hook handling.

pub mod activate;
pub mod agy;
pub mod background;
pub mod barrier;
pub mod brief;
pub mod context;
pub mod drift;
pub mod epistemic;
pub mod first_edit;
pub mod gates;
mod gates_chisel;
pub mod handback;
pub mod hook;
pub mod hub;
pub mod measure;
pub mod memory;
pub mod portable_brief;
pub mod praxis;
pub mod protect;
pub mod quiet;
pub mod ready;
pub mod recall_sync;
pub mod relay;
pub mod reuse;
mod run;
pub mod snapshot;
pub mod spend;
pub mod start;
pub mod stores;
pub mod verdict;
pub mod warm;

pub use brief::{assemble, compose_brief, compose_brief_with, Section};
pub use hook::run_hook;
pub use run::{
    adopt_orphans, run_command, run_command_env, run_command_input, set_child_env, set_program_env,
    CmdOut,
};
