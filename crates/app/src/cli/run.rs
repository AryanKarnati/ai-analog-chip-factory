//! `run`: an order runs headlessly until it finishes.
#![allow(unused_variables, dead_code)] // SKELETON: remove when every todo!() is gone

use super::{Console, Run};
use factory_core::Result;
use factory_guard::Place;

/// True when the order finished.
pub fn run(args: &Run, place: Place, con: &mut Console) -> Result<bool> { todo!() }
