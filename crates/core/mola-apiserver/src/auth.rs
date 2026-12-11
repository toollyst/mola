//! Bearer token authentication.
//!
//! Tokens come from a file, one `token,user` per line; blank lines and lines starting with
//! `#` are skipped. The file is read again when it changes, so tokens can be added or revoked
//! without a restart. Every authenticated user may do everything until RBAC exists.

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use axum::{
    extract::{Request, State},
    http::header::AUTHORIZATION,
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::{error::ApiError, files};

/// Who made a request, added to the request's extensions after authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User(pub String);

/// The accepted tokens.
#[derive(Clone)]
pub struct Tokens(Arc<Source>);

enum Source {
    Fixed(HashMap<String, String>),
    File(files::Reloading<HashMap<String, String>>),
}

impl Tokens {
    /// Tokens from a file, read again when it changes. Fails if the file cannot be read or
    /// has no tokens.
    pub fn from_file(path: impl Into<PathBuf>) -> Result<Self, String> {
        let source = files::Reloading::new(vec![path.into()], |paths| parse(&files::read(&paths[0])?))?;
        Ok(Self(Arc::new(Source::File(source))))
    }

    /// A fixed set of `(token, user)` pairs.
    pub fn fixed<T: Into<String>, U: Into<String>>(pairs: impl IntoIterator<Item = (T, U)>) -> Self {
        let map = pairs.into_iter().map(|(t, u)| (t.into(), u.into())).collect();
        Self(Arc::new(Source::Fixed(map)))
    }

    fn user(&self, token: &str) -> Option<String> {
        match &*self.0 {
            Source::Fixed(map) => map.get(token).cloned(),
            Source::File(file) => file.get().get(token).cloned(),
        }
    }
}

/// Reads `token,user` lines.
fn parse(text: &str) -> Result<HashMap<String, String>, String> {
    let mut map = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (token, user) = line
            .split_once(',')
            .map(|(t, u)| (t.trim(), u.trim()))
            .filter(|(t, u)| !t.is_empty() && !u.is_empty())
            .ok_or_else(|| format!("line {}: expected `token,user`", i + 1))?;
        map.insert(token.to_owned(), user.to_owned());
    }
    if map.is_empty() {
        return Err("no tokens".into());
    }
    Ok(map)
}

/// Middleware: rejects requests without a known bearer token with 401.
pub(crate) async fn require(State(tokens): State<Tokens>, mut req: Request, next: Next) -> Response {
    let token = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    match token.and_then(|t| tokens.user(t)) {
        Some(user) => {
            let user = User(user);
            req.extensions_mut().insert(user.clone());
            let mut res = next.run(req).await;
            // For the request log, which sees only the response.
            res.extensions_mut().insert(user);
            res
        }
        None => ApiError::unauthorized().into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn token_lines() {
        let map = parse("# admins\n\nabc,alice\n  def , bob  \n").unwrap();
        assert_eq!(map.get("abc").map(String::as_str), Some("alice"));
        assert_eq!(map.get("def").map(String::as_str), Some("bob"));
        assert_eq!(parse("abc").unwrap_err(), "line 1: expected `token,user`");
        assert_eq!(parse("x,y\n,bob").unwrap_err(), "line 2: expected `token,user`");
        assert_eq!(parse("# none\n").unwrap_err(), "no tokens");
    }
}
