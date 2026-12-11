//! The shared contract suites, run against Postgres.

mod common;

use std::sync::Arc;

use common::pg;

mola_conformance::resource_store_tests!(async || pg(None).await.map(|p| Arc::new(p.resource_store())));

mod small_history {
    use super::*;
    mola_conformance::resource_store_tests!(
        async || pg(Some(8)).await.map(|p| Arc::new(p.resource_store())),
        history = 8
    );
}

mola_conformance::lease_tests!(async || pg(None).await.map(|p| Arc::new(p.lease())));
