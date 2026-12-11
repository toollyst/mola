//! The fakes must pass the same suites as real parts.

use std::sync::Arc;

use mola_conformance::Fixture;
use mola_fakes::{MemLease, MemStore};

mola_conformance::resource_store_tests!(async || Some(Fixture::new(Arc::new(MemStore::new()))));

mod small_history {
    use super::*;
    mola_conformance::resource_store_tests!(
        async || Some(Fixture::new(Arc::new(MemStore::with_history(8)))),
        history = 8
    );
}

mola_conformance::lease_tests!(async || Some(Fixture::new(Arc::new(MemLease::new()))));
