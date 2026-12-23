//! The commands that read or change one order: order, status, sign, foundry, change, show.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use super::{Change, Console, Foundry, Order, Sign};
use crate::factory::Factory;
use factory_core::Result;
use serde_json::Value;

/// Each prints for the person. True: exit code 0. False: exit code 1, and why was printed. An error: `execute` prints it.
pub fn order(args: &Order, f: &Factory, con: &mut Console) -> Result<bool> { todo!() }
pub fn status(order: &str, f: &Factory, con: &mut Console) -> Result<bool> { todo!() }
pub fn sign(args: &Sign, f: &Factory, con: &mut Console) -> Result<bool> { todo!() }
pub fn foundry(args: &Foundry, f: &Factory, con: &mut Console) -> Result<bool> { todo!() }
pub fn change(args: &Change, f: &Factory, con: &mut Console) -> Result<bool> { todo!() }
pub fn show(order: &str, task: Option<&str>, f: &Factory, con: &mut Console) -> Result<bool> { todo!() }

/// One line of an order's log: clock, kind, task and message. `event`: `{"ts", "kind", "task_id", "message"}`.
pub fn event_line(event: &Value) -> String { todo!() }
