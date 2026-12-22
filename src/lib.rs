//! Braid forks a running program into many machines and merges what they wrote back into it.
//!
//! - `arena`: memory that knows which of its pages the program wrote since the fork.
//! - `patch`: what one copy changed, and how the changes of many copies go together.
//! - `join`: how the copies' changes get to the program they came from.
//! - `c`: the same for other languages. The Python package is built on it.
//!
//! Nothing here knows how a machine is forked.

pub mod arena;
pub mod c;
pub mod join;
pub mod patch;

pub use arena::Arena;
pub use join::{Gate, Report, Waiting};
pub use patch::{Layout, Patch, Refused, Region, Rule};
