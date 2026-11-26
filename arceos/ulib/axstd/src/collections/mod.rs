//! Collection types, similar to [`std::collections`].
//!
//! The containers from [`alloc::collections`] are re-exported directly. In
//! addition, a [`HashMap`] is provided here because `alloc` does not contain
//! one (it lives in `std` on a normal platform).

pub use alloc::collections::*;

mod hash_map;

pub use hash_map::{DefaultHasher, HashMap};
