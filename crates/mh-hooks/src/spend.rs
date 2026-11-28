//! Spend fed from the host's session records (contract C10).

use crate::CmdOut;
use std::path::Path;
use std::time::Duration;

/// Runs `libellus spend --stdin`: (lines, working directory, time limit).
pub type Feed<'a> = dyn Fn(&str, &Path, Duration) -> Result<CmdOut, String> + Sync + 'a;
