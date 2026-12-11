//! Conformance test suite per contract. Every implementation must pass it.
//!
//! An implementation crate runs a whole suite with one macro in its tests. Each case becomes
//! its own `#[tokio::test]`, so the crate needs `tokio` (`macros`, `rt`) as a dev-dependency:
//!
//! ```ignore
//! use mola_conformance::Fixture;
//!
//! mola_conformance::resource_store_tests!(async || Some(Fixture::new(Arc::new(MyStore::new()))));
//! mola_conformance::resource_store_tests!(async || Some(Fixture::new(Arc::new(MyStore::new()))), history = 16);
//! mola_conformance::lease_tests!(async || Some(Fixture::new(Arc::new(MyLease::new()))));
//! ```
//!
//! The async closure runs once per case and returns the implementation to test, or `None`
//! to skip the case (for example when no database is configured). A [`Fixture`] can carry a
//! cleanup step, such as dropping a test database; it runs after the case, also when the case
//! fails. `history = n` adds the case for stores that keep the last `n` changes; give it a
//! store of its own, since it pushes out other cases' history.

pub mod lease;
pub mod store;

use std::{
    future::Future,
    panic::AssertUnwindSafe,
    sync::atomic::{AtomicU64, Ordering},
};

use futures::{FutureExt, future::BoxFuture};

/// The implementation under test, and what to do once a test is done with it.
pub struct Fixture<T> {
    subject: T,
    cleanup: Option<BoxFuture<'static, ()>>,
}

impl<T> Fixture<T> {
    pub fn new(subject: T) -> Self {
        Self {
            subject,
            cleanup: None,
        }
    }

    /// Runs `f` after the test, whether it passed or failed.
    pub fn cleanup(mut self, f: impl Future<Output = ()> + Send + 'static) -> Self {
        self.cleanup = Some(Box::pin(f));
        self
    }

    /// Hands the test something made from the subject, keeping the cleanup.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Fixture<U> {
        Fixture {
            subject: f(self.subject),
            cleanup: self.cleanup,
        }
    }

    /// Runs `test` on the subject, then the cleanup. A panic in `test` is raised again after
    /// the cleanup, so the test still fails.
    pub async fn run<F>(self, test: impl FnOnce(T) -> F)
    where
        F: Future<Output = ()>,
    {
        let result = AssertUnwindSafe(test(self.subject)).catch_unwind().await;
        if let Some(cleanup) = self.cleanup {
            cleanup.await;
        }
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}

/// Lowercase hex id, unique within the process and unlikely to repeat across runs, so cases
/// can share one backend.
fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    format!(
        "{:x}{:x}",
        nanos & 0xffff_ffff_ffff,
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[doc(hidden)]
#[macro_export]
macro_rules! __cases {
    ($make:expr, $module:ident, [$($case:ident),* $(,)?]) => {
        $(
            #[tokio::test]
            async fn $case() {
                match ($make)().await {
                    Some(fixture) => fixture.run(|it| $crate::$module::$case(it)).await,
                    None => eprintln!("skipped: backend not configured"),
                }
            }
        )*
    };
}

/// Every ResourceStore case as a test, in a module named `resource_store_conformance`.
#[macro_export]
macro_rules! resource_store_tests {
    ($make:expr $(, history = $history:expr)? $(,)?) => {
        mod resource_store_conformance {
            #[allow(unused_imports)]
            use super::*;

            $crate::__cases!($make, store, [
                create_fills_metadata,
                create_existing_is_rejected,
                get_missing_is_none,
                invalid_object_is_rejected,
                update_checks_revision,
                concurrent_updates_one_wins,
                generation_follows_spec,
                delete_checks_revision,
                list_filters_by_kind_and_namespace,
                watch_continues_from_list,
                watch_replays_history,
            ]);

            $(
                #[tokio::test]
                async fn watch_from_compacted_revision_is_expired() {
                    match ($make)().await {
                        Some(fixture) => {
                            fixture
                                .run(|it| $crate::store::watch_from_compacted_revision_is_expired(it, $history))
                                .await
                        }
                        None => eprintln!("skipped: backend not configured"),
                    }
                }
            )?
        }
    };
}

/// Every Lease case as a test, in a module named `lease_conformance`.
#[macro_export]
macro_rules! lease_tests {
    ($make:expr $(,)?) => {
        mod lease_conformance {
            #[allow(unused_imports)]
            use super::*;

            $crate::__cases!(
                $make,
                lease,
                [
                    one_holder_at_a_time,
                    reacquire_by_holder_keeps_token,
                    expired_lease_goes_to_next_holder,
                    renew_extends,
                    renew_after_expiry_is_lost,
                    release_frees_at_once,
                    stale_token_is_lost,
                ]
            );
        }
    };
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use futures::FutureExt;

    use super::Fixture;

    fn tracked() -> (Fixture<u8>, Arc<AtomicBool>) {
        let cleaned = Arc::new(AtomicBool::new(false));
        let flag = cleaned.clone();
        let fixture = Fixture::new(1).cleanup(async move { flag.store(true, Ordering::SeqCst) });
        (fixture, cleaned)
    }

    #[tokio::test]
    async fn cleanup_runs_after_a_passing_test() {
        let (fixture, cleaned) = tracked();
        fixture.map(|n| n + 1).run(async |n| assert_eq!(n, 2)).await;
        assert!(cleaned.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cleanup_runs_after_a_failing_test_and_the_failure_stays() {
        let (fixture, cleaned) = tracked();
        let outcome = std::panic::AssertUnwindSafe(fixture.run(async |_| panic!("case failed")))
            .catch_unwind()
            .await;
        assert!(outcome.is_err(), "the panic is raised again");
        assert!(cleaned.load(Ordering::SeqCst));
    }
}
