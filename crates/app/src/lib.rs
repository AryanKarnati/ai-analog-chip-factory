//! The factory itself: the task loop, the loops that run it, the web server and the command line.

pub mod cli;
pub mod disk;
pub mod factory;
pub mod loops;
pub mod server;
pub mod taskloop;

#[cfg(test)]
mod e2e_tests;
#[cfg(test)]
mod web_tests;
