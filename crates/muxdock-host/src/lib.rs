//! Background project execution, independent of every desktop client.

mod actions;
pub mod config;
mod execution;
pub mod service;
pub mod store;
mod transport;
mod uploads;

#[cfg(test)]
mod tests;
