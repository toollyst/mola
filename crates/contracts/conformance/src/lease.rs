//! Lease conformance cases. Run them all with [`crate::lease_tests!`].
//!
//! Expiry is tested with real time: a short TTL and a sleep past it.

use std::{sync::Arc, time::Duration};

use mola_parts::lease::{Lease, LeaseError};

use crate::unique;

type Leases = Arc<dyn Lease>;

// Long enough that a busy machine (CI, parallel tests) still renews in time.
const TTL: Duration = Duration::from_millis(1000);
const PAST_TTL: Duration = Duration::from_millis(1500);
const LONG: Duration = Duration::from_secs(30);

fn lease_name(case: &str) -> String {
    format!("{case}-{}", unique())
}

pub async fn one_holder_at_a_time(l: Leases) {
    let n = lease_name("one");
    let a = l
        .acquire(&n, "a", LONG)
        .await
        .unwrap()
        .expect("free lease is taken");
    assert_eq!((a.name.as_str(), a.holder.as_str()), (n.as_str(), "a"));
    assert!(a.expires_at > jiff::Timestamp::now());
    assert_eq!(
        l.acquire(&n, "b", LONG).await.unwrap(),
        None,
        "held lease is not given to b"
    );
    // Other names are independent.
    assert!(
        l.acquire(&lease_name("other"), "b", LONG)
            .await
            .unwrap()
            .is_some()
    );
}

pub async fn reacquire_by_holder_keeps_token(l: Leases) {
    let n = lease_name("again");
    let first = l.acquire(&n, "a", LONG).await.unwrap().unwrap();
    let again = l
        .acquire(&n, "a", LONG)
        .await
        .unwrap()
        .expect("holder gets it again");
    assert_eq!(again.token, first.token);
}

pub async fn expired_lease_goes_to_next_holder(l: Leases) {
    let n = lease_name("expire");
    let a = l.acquire(&n, "a", TTL).await.unwrap().unwrap();
    tokio::time::sleep(PAST_TTL).await;
    let b = l
        .acquire(&n, "b", LONG)
        .await
        .unwrap()
        .expect("expired lease is free");
    assert!(b.token > a.token, "new holder gets a larger fencing token");
    assert_eq!(
        l.renew(&a, LONG).await,
        Err(LeaseError::Lost),
        "old holder lost it"
    );
}

pub async fn renew_extends(l: Leases) {
    let n = lease_name("renew");
    let a = l.acquire(&n, "a", TTL).await.unwrap().unwrap();
    for _ in 0..4 {
        tokio::time::sleep(TTL / 3).await;
        let r = l.renew(&a, TTL).await.expect("renewed in time");
        assert_eq!(r.token, a.token, "renewing keeps the token");
    }
    // Total time is past the first TTL, but renewals kept it.
    assert_eq!(l.acquire(&n, "b", LONG).await.unwrap(), None);
}

pub async fn renew_after_expiry_is_lost(l: Leases) {
    let n = lease_name("late");
    let a = l.acquire(&n, "a", TTL).await.unwrap().unwrap();
    tokio::time::sleep(PAST_TTL).await;
    assert_eq!(l.renew(&a, LONG).await, Err(LeaseError::Lost));
}

pub async fn release_frees_at_once(l: Leases) {
    let n = lease_name("release");
    let a = l.acquire(&n, "a", LONG).await.unwrap().unwrap();
    l.release(&a).await.unwrap();
    let b = l
        .acquire(&n, "b", LONG)
        .await
        .unwrap()
        .expect("released lease is free");
    assert!(b.token > a.token);
    assert_eq!(l.renew(&a, LONG).await, Err(LeaseError::Lost));
    // Releasing a lost lease is fine and does not free b's lease.
    l.release(&a).await.unwrap();
    assert_eq!(l.acquire(&n, "c", LONG).await.unwrap(), None);
}

pub async fn stale_token_is_lost(l: Leases) {
    let n = lease_name("stale");
    let old = l.acquire(&n, "a", TTL).await.unwrap().unwrap();
    tokio::time::sleep(PAST_TTL).await;
    let new = l
        .acquire(&n, "a", LONG)
        .await
        .unwrap()
        .expect("holder takes its expired lease again");
    assert!(
        new.token > old.token,
        "taking it again after expiry is a new term"
    );
    assert_eq!(
        l.renew(&old, LONG).await,
        Err(LeaseError::Lost),
        "the old term cannot be renewed"
    );
    l.release(&old).await.unwrap();
    assert_eq!(
        l.acquire(&n, "b", LONG).await.unwrap(),
        None,
        "releasing the old term does not free the new one"
    );
    l.renew(&new, LONG).await.expect("the new term is held");
}
