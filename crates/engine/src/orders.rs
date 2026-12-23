//! Orders: placing, changing, pausing, what they inherit from earlier ones, and what they may spend.
#![allow(unused_variables, dead_code, unused_imports)] // SKELETON: remove when every todo!() is gone

use crate::Engine;
use factory_core::Result;
use factory_core::contracts::{OrderRow, OrderStatus, Settings};
use indexmap::IndexMap;
use serde_json::Value;

/// What a stage has spent over all runs of its tasks, and its cap when it has one (DESIGN 5.5 cost schedule).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StageMoney {
    pub spent: f64,
    pub cap: Option<f64>,
}

impl Engine {
    /// Creates an order from the form: every task, the first pages, then refresh. Returns the order id.
    pub fn place_order(&self, form: &Value) -> Result<String> { todo!() }
    pub fn set_order_status(&self, order_id: &str, status: OrderStatus, note: &str) -> Result<()> { todo!() }
    pub fn update_order_settings(&self, order_id: &str, settings: &Settings) -> Result<()> { todo!() }
    /// A person changes the order's form. Returns the changed fields.
    pub fn change_order(&self, order_id: &str, form: &Value) -> Result<Vec<String>> { todo!() }
    pub fn orders(&self) -> Result<Vec<OrderRow>> { todo!() }
    pub fn running_orders(&self) -> Result<Vec<String>> { todo!() }
    pub fn open_orders(&self) -> Result<Vec<String>> { todo!() }
    pub fn order_settings(&self, order_id: &str) -> Result<Settings> { todo!() }
    /// The factory's settings for orders placed from now on; stored.
    pub fn update_settings(&self, settings: &Settings) -> Result<()> { todo!() }
    pub fn spent(&self, order_id: &str) -> Result<f64> { todo!() }
    pub fn stage_money(&self, order_id: &str) -> Result<IndexMap<String, StageMoney>> { todo!() }
    pub fn money_left(&self, order_id: &str, task_id: &str) -> Result<f64> { todo!() }
    pub(crate) fn raise_stage_cap(&self, order_id: &str, task_id: &str, task_cap: f64) -> Result<()> { todo!() }
}
