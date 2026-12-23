//! The backends: how an agent call is carried out.

pub mod away;
pub mod claude_code;
pub mod command;
pub mod dryrun;

/// The error a call gives when its lease was lost or it was cancelled.
pub(crate) const CANCELLED: &str = "cancelled: the lease was lost";

use crate::machine::Machine;
use factory_core::Error;
use factory_core::Result;
use factory_core::contracts::{AgentBackend, AgentConfig, BackendFactory, Settings};
use factory_core::py;
use factory_guard::{Guard, Limits};
use std::num::NonZeroUsize;
use std::sync::Arc;

use self::claude_code::ClaudeCodeBackend;
use self::command::CommandBackend;
use self::dryrun::DryRunBackend;

/// The backend an agent config names. Error::Invalid for an unknown one.
pub fn make_backend(
    cfg: &AgentConfig,
    settings: &Settings,
    guard: &Arc<Guard>,
    machine: &Arc<Machine>,
) -> Result<Arc<dyn AgentBackend>> {
    match cfg.kind.as_str() {
        "dryrun" => Ok(Arc::new(DryRunBackend::try_new(cfg, settings, None)?)),
        "claude-code" => Ok(Arc::new(ClaudeCodeBackend::new(cfg, settings, guard.clone(), machine.clone()))),
        "command" => Ok(Arc::new(CommandBackend::new(cfg, settings, guard.clone(), machine.clone()))),
        other => Err(Error::invalid(format!(
            "unknown agent backend type {} (expected dryrun, claude-code or command)",
            py::repr_str(other)
        ))),
    }
}

/// `make_backend` with the guard and the machine filled in: what the task loop and the council use.
pub fn backend_factory(guard: Arc<Guard>, machine: Arc<Machine>) -> BackendFactory {
    Arc::new(move |cfg, settings| make_backend(cfg, settings, &guard, &machine))
}

/// The environment variables that keep each program's thread pools small, for the programs of a job (an agent's or a
/// test's). Each thread of a maths library takes memory of its own, so the cores are shared between the jobs that run
/// at once. The caller sets each one unless it is already set.
pub fn thread_vars(guard: &Guard) -> Vec<(&'static str, String)> {
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let threads = thread_count(cores, guard.limits()).to_string();
    vec![
        ("OMP_NUM_THREADS", threads.clone()),
        ("OPENBLAS_NUM_THREADS", threads.clone()),
        ("MKL_NUM_THREADS", threads.clone()),
        ("NUMEXPR_NUM_THREADS", threads),
        ("MALLOC_ARENA_MAX", "2".to_string()),
    ]
}

/// Threads for one job: the cores shared between the jobs that fit at once. Without limits (the dry run's guard), a
/// quarter of the cores. Never less than 1.
pub fn thread_count(cores: usize, limits: Limits) -> usize {
    let cores = cores.max(1);
    if limits.total == 0 {
        return (cores / 4).max(1);
    }
    let per_job_half = (limits.per_job / 2).max(1);
    let jobs = usize::try_from(limits.total / per_job_half).unwrap_or(usize::MAX).max(1);
    (cores / jobs).max(1)
}
