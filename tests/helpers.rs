#![cfg(feature = "compat_0_5")]

//! Test helper: re-export default store with no TTL for test convenience.

pub use proc_tree::DefaultStore as TestStore;
