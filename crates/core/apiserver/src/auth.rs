//! Bearer token authentication.
//!
//! A token is either in the token file or a service account token:
//!
//! - The token file has one `token,user` or `token,user,group1;group2` per line; blank lines
//!   and lines starting with `#` are skipped. The file is read again when it changes, so
//!   tokens can be added or revoked without a restart.
//! - Service account tokens are issued by the API (see the `tokens` module) and known
//!   through the watch cache. Their user is `system:serviceaccount:{namespace}:{name}`, in
//!   the groups `system:serviceaccounts` and `system:serviceaccounts:{namespace}`.
//!
//! Every signed-in user is also in `system:authenticated`. What a user may do is decided by
//! RBAC (see the `rbac` module); users in [`Admins`] may do everything.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use axum::{
    extract::{Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio::sync::watch;

use crate::{
    error::ApiError,
    files,
    rbac::{self, AUTHENTICATED, Ask, Grant, Policy},
    tokens,
};

/// Who made a request, added to the request's extensions after authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub name: String,
    pub groups: Vec<String>,
}

/// The accepted token file tokens.
#[derive(Clone)]
pub struct Tokens(Arc<Source>);

type TokenMap = HashMap<String, (String, Vec<String>)>;

enum Source {
    Fixed(TokenMap),
    File(files::Reloading<TokenMap>),
}

impl Tokens {
    /// Tokens from a file, read again when it changes. Fails if the file cannot be read or
    /// has no tokens.
    pub fn from_file(path: impl Into<PathBuf>) -> Result<Self, String> {
        let source = files::Reloading::new(vec![path.into()], |paths| parse(&files::read(&paths[0])?))?;
        Ok(Self(Arc::new(Source::File(source))))
    }

    /// A fixed set of `(token, user)` pairs, with no groups.
    pub fn fixed<T: Into<String>, U: Into<String>>(pairs: impl IntoIterator<Item = (T, U)>) -> Self {
        let map = pairs
            .into_iter()
            .map(|(t, u)| (t.into(), (u.into(), Vec::new())))
            .collect();
        Self(Arc::new(Source::Fixed(map)))
    }

    /// A fixed set of `(token, user, groups)`.
    pub fn fixed_with_groups<T: Into<String>, U: Into<String>, G: Into<String>>(
        entries: impl IntoIterator<Item = (T, U, Vec<G>)>,
    ) -> Self {
        let map = entries
            .into_iter()
            .map(|(t, u, g)| (t.into(), (u.into(), g.into_iter().map(Into::into).collect())))
            .collect();
        Self(Arc::new(Source::Fixed(map)))
    }

    fn user(&self, token: &str) -> Option<(String, Vec<String>)> {
        match &*self.0 {
            Source::Fixed(map) => map.get(token).cloned(),
            Source::File(file) => file.get().get(token).cloned(),
        }
    }

    /// Changes whenever the token file is reloaded; reads it again if it changed.
    pub(crate) fn version(&self) -> u64 {
        match &*self.0 {
            Source::Fixed(_) => 0,
            Source::File(file) => file.version(),
        }
    }
}

/// Reads `token,user` and `token,user,group1;group2` lines.
fn parse(text: &str) -> Result<TokenMap, String> {
    let mut map = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = || {
            format!(
                "line {}: expected `token,user` or `token,user,group1;group2`",
                i + 1
            )
        };
        let mut parts = line.splitn(3, ',').map(str::trim);
        let token = parts.next().filter(|t| !t.is_empty()).ok_or_else(bad)?;
        let user = parts.next().filter(|u| !u.is_empty()).ok_or_else(bad)?;
        let groups = match parts.next() {
            None => Vec::new(),
            Some(g) => {
                let groups: Vec<String> = g.split(';').map(|g| g.trim().to_owned()).collect();
                if groups.iter().any(String::is_empty) {
                    return Err(bad());
                }
                groups
            }
        };
        map.insert(token.to_owned(), (user.to_owned(), groups));
    }
    if map.is_empty() {
        return Err("no tokens".into());
    }
    Ok(map)
}

/// Users and groups allowed everything without a binding, so the first bindings can be made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Admins {
    users: HashSet<String>,
    groups: HashSet<String>,
}

impl Admins {
    /// From entries such as `alice` (a user) and `group:ops` (a group).
    pub fn new<S: AsRef<str>>(entries: impl IntoIterator<Item = S>) -> Result<Self, String> {
        let mut admins = Self::default();
        for entry in entries {
            let entry = entry.as_ref().trim();
            match entry.strip_prefix("group:") {
                Some(g) if !g.trim().is_empty() => {
                    admins.groups.insert(g.trim().to_owned());
                }
                Some(_) => return Err("\"group:\" needs a group name after it".into()),
                None if entry.is_empty() => return Err("an admin entry is empty".into()),
                None => {
                    admins.users.insert(entry.to_owned());
                }
            }
        }
        Ok(admins)
    }

    pub fn contains(&self, user: &User) -> bool {
        self.users.contains(&user.name) || user.groups.iter().any(|g| self.groups.contains(g))
    }
}

/// Why an open watch ends when its token stops working.
pub(crate) const TOKEN_GONE: &str = "the token was revoked or no longer works";

/// A signed-in user and until when the token holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    pub user: User,
    pub expires_at: Option<jiff::Timestamp>,
}

/// The bearer token of a request, kept so an open watch can check it again.
#[derive(Clone)]
pub(crate) struct Credential(pub String);

pub(crate) enum Authn {
    Known(Identity),
    Unknown,
    /// A service account token, before the policy was first read from the store.
    NotReady,
}

/// RBAC is not ready yet: only configured admins are served.
#[derive(Debug)]
pub(crate) struct NotReady;

/// Authentication and authorization, shared by every request.
#[derive(Clone)]
pub(crate) struct Access(Arc<Inner>);

struct Inner {
    tokens: Tokens,
    admins: Admins,
    policy: rbac::Shared,
    /// Bumped when the token file is reloaded.
    files: watch::Receiver<u64>,
}

impl Access {
    pub fn new(tokens: Tokens, admins: Admins, policy: rbac::Shared, files: watch::Receiver<u64>) -> Self {
        Self(Arc::new(Inner {
            tokens,
            admins,
            policy,
            files,
        }))
    }

    pub fn authenticate(&self, token: &str) -> Authn {
        if let Some((name, mut groups)) = self.0.tokens.user(token) {
            groups.push(AUTHENTICATED.to_owned());
            return Authn::Known(Identity {
                user: User { name, groups },
                expires_at: None,
            });
        }
        if !token.starts_with(tokens::PREFIX) {
            return Authn::Unknown;
        }
        let policy = self.policy();
        if !policy.ready {
            return Authn::NotReady;
        }
        match policy.token(&tokens::hash(token), jiff::Timestamp::now()) {
            Some(t) => Authn::Known(Identity {
                user: User {
                    name: format!("system:serviceaccount:{}:{}", t.namespace, t.service_account),
                    groups: vec![
                        "system:serviceaccounts".to_owned(),
                        format!("system:serviceaccounts:{}", t.namespace),
                        AUTHENTICATED.to_owned(),
                    ],
                },
                expires_at: t.expires_at,
            }),
            None => Authn::Unknown,
        }
    }

    pub fn is_admin(&self, user: &User) -> bool {
        self.0.admins.contains(user)
    }

    pub fn policy(&self) -> Arc<Policy> {
        self.0.policy.borrow().clone()
    }

    /// Changes to the policy, for open watches and for waiting on writes.
    pub fn policy_changes(&self) -> rbac::Shared {
        self.0.policy.clone()
    }

    pub fn file_changes(&self) -> watch::Receiver<u64> {
        self.0.files.clone()
    }

    /// A policy to decide with, unless the user is an admin.
    fn deciding(&self, user: &User) -> Result<Option<Arc<Policy>>, NotReady> {
        if self.is_admin(user) {
            return Ok(None);
        }
        let policy = self.policy();
        if policy.ready {
            Ok(Some(policy))
        } else {
            Err(NotReady)
        }
    }

    pub fn allowed(&self, user: &User, ask: &Ask) -> Result<bool, NotReady> {
        Ok(self.deciding(user)?.is_none_or(|p| p.allowed(user, ask)))
    }

    pub fn sees(&self, user: &User, namespace: &str) -> Result<bool, NotReady> {
        Ok(self.deciding(user)?.is_none_or(|p| p.sees(user, namespace)))
    }

    pub fn grant(&self, user: &User, verb: &str, resource: &str) -> Result<Grant, NotReady> {
        Ok(match self.deciding(user)? {
            None => Grant::everything(),
            Some(p) => p.grant(user, verb, resource),
        })
    }

    /// Whether `user` may give `rules` to others in `namespace` (everywhere when `None`).
    pub fn covers(
        &self,
        user: &User,
        rules: &[mola_types::PolicyRule],
        namespace: Option<&str>,
    ) -> Result<bool, NotReady> {
        Ok(self
            .deciding(user)?
            .is_none_or(|p| p.covers(user, rules, namespace)))
    }
}

impl From<NotReady> for ApiError {
    fn from(_: NotReady) -> Self {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Unavailable",
            "permissions are still loading from the store; try again shortly",
        )
    }
}

/// Middleware: rejects requests without a known bearer token with 401.
pub(crate) async fn require(State(access): State<Access>, mut req: Request, next: Next) -> Response {
    let token = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .map(str::to_owned);
    let Some(token) = token else {
        return ApiError::unauthorized().into_response();
    };
    match access.authenticate(&token) {
        Authn::Known(identity) => {
            let user = identity.user.clone();
            req.extensions_mut().insert(identity);
            req.extensions_mut().insert(Credential(token));
            let mut res = next.run(req).await;
            // For the request log, which sees only the response.
            res.extensions_mut().insert(user);
            res
        }
        Authn::Unknown => ApiError::unauthorized().into_response(),
        Authn::NotReady => ApiError::from(NotReady).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_lines() {
        let map = parse("# admins\n\nabc,alice\n  def , bob , ops ; dev \n").unwrap();
        assert_eq!(map["abc"], ("alice".to_owned(), vec![]));
        assert_eq!(
            map["def"],
            ("bob".to_owned(), vec!["ops".to_owned(), "dev".to_owned()])
        );
        let expected = "expected `token,user` or `token,user,group1;group2`";
        assert_eq!(parse("abc").unwrap_err(), format!("line 1: {expected}"));
        assert_eq!(parse("x,y\n,bob").unwrap_err(), format!("line 2: {expected}"));
        assert_eq!(parse("x,y,a;;b").unwrap_err(), format!("line 1: {expected}"));
        assert_eq!(parse("x,y,").unwrap_err(), format!("line 1: {expected}"));
        assert_eq!(parse("# none\n").unwrap_err(), "no tokens");
    }

    #[test]
    fn admins() {
        let admins = Admins::new(["alice", "group:ops"]).unwrap();
        let user = |name: &str, groups: &[&str]| User {
            name: name.into(),
            groups: groups.iter().map(|g| g.to_string()).collect(),
        };
        assert!(admins.contains(&user("alice", &[])));
        assert!(admins.contains(&user("bob", &["dev", "ops"])));
        assert!(!admins.contains(&user("bob", &["dev"])));
        assert!(!admins.contains(&user("ops", &[])), "a group is not a user");
        assert!(Admins::new(["group:"]).is_err());
        assert!(Admins::new([" "]).is_err());
        assert_eq!(Admins::new(Vec::<String>::new()).unwrap(), Admins::default());
    }
}
