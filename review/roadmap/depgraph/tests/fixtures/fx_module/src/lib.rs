//! Fixture crate for the interim module scanner.
pub mod low;
pub mod mid;
pub mod high;
mod noise;

pub use high::Thing;

#[cfg(test)]
mod tests;
