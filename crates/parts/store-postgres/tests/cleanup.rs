//! A test's schema is dropped when the test ends, also when it fails.

mod common;

use std::panic::AssertUnwindSafe;

use futures::FutureExt;

#[tokio::test]
async fn failed_test_drops_its_schema() {
    let Some(db) = common::pg(None).await else { return };
    let mut schema = String::new();
    let outcome = AssertUnwindSafe(db.run(async |pg| {
        schema = pg.schema().to_owned();
        assert!(common::test_schemas().await.unwrap().contains(&schema));
        panic!("case failed");
    }))
    .catch_unwind()
    .await;
    assert!(outcome.is_err(), "the failure is kept");
    assert!(!schema.is_empty());
    assert!(
        !common::test_schemas().await.unwrap().contains(&schema),
        "{schema} was dropped"
    );
}
