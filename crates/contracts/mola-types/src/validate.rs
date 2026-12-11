//! Field checks and the error they produce.

use std::fmt;

/// One rejected field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    /// Dotted path, such as `spec.targets[0].provider.name`.
    pub field: String,
    pub message: String,
}

/// Every rejected field of one resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub errors: Vec<FieldError>,
}

impl ValidationError {
    pub fn has(&self, field: &str) -> bool {
        self.errors.iter().any(|e| e.field == field)
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, e) in self.errors.iter().enumerate() {
            if i > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{}: {}", e.field, e.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for ValidationError {}

/// Collects field errors during validation.
#[derive(Debug, Default)]
pub struct Errors(Vec<FieldError>);

impl Errors {
    pub fn add(&mut self, field: impl Into<String>, message: impl Into<String>) {
        self.0.push(FieldError {
            field: field.into(),
            message: message.into(),
        });
    }

    pub fn into_result(self) -> Result<(), ValidationError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(ValidationError { errors: self.0 })
        }
    }
}

const LABEL_MAX: usize = 63;
const SUBDOMAIN_MAX: usize = 253;

fn alnum_lower(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

/// RFC 1123 label: at most 63 of `a-z 0-9 -`, starting and ending with a letter or digit.
pub fn is_dns_label(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= LABEL_MAX
        && alnum_lower(b[0])
        && alnum_lower(b[b.len() - 1])
        && b.iter().all(|&c| alnum_lower(c) || c == b'-')
}

/// RFC 1123 subdomain: at most 253 characters of dot-separated labels.
pub fn is_dns_subdomain(s: &str) -> bool {
    !s.is_empty() && s.len() <= SUBDOMAIN_MAX && s.split('.').all(is_dns_label)
}

/// Resource names: RFC 1123 subdomain, so `gpt-4.1` and `qwen3-32b` are both valid.
pub fn check_name(errs: &mut Errors, field: &str, s: &str) {
    if !is_dns_subdomain(s) {
        errs.add(
            field,
            "must be lowercase letters, digits, '-' and '.', start and end with a letter or digit, \
             at most 253 characters",
        );
    }
}

/// Namespace names: RFC 1123 label.
pub fn check_namespace(errs: &mut Errors, field: &str, s: &str) {
    if !is_dns_label(s) {
        errs.add(
            field,
            "must be lowercase letters, digits and '-', start and end with a letter or digit, \
             at most 63 characters",
        );
    }
}

/// The name part of a label key, or a label value: at most 63 of `A-Z a-z 0-9 - _ .`,
/// starting and ending with a letter or digit. Values may also be empty.
fn is_label_word(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= LABEL_MAX
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

/// Label keys: `name` or `prefix/name`, where `prefix` is a DNS subdomain.
pub fn check_label_key(errs: &mut Errors, field: &str, key: &str) {
    let ok = match key.split_once('/') {
        Some((prefix, name)) => is_dns_subdomain(prefix) && is_label_word(name),
        None => is_label_word(key),
    };
    if !ok {
        errs.add(
            field,
            "invalid label key: `name` or `prefix/name`, see Kubernetes label rules",
        );
    }
}

pub fn check_label_value(errs: &mut Errors, field: &str, value: &str) {
    if !value.is_empty() && !is_label_word(value) {
        errs.add(
            field,
            "invalid label value: at most 63 of A-Z a-z 0-9 - _ ., alphanumeric at both ends",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert!(is_dns_label("acme"));
        assert!(is_dns_label("a-1"));
        assert!(is_dns_label(&"a".repeat(63)));
        assert!(!is_dns_label(&"a".repeat(64)));
        for bad in ["", "-a", "a-", "Acme", "a_b", "a.b", "한글"] {
            assert!(!is_dns_label(bad), "{bad:?}");
        }
    }

    #[test]
    fn subdomains() {
        assert!(is_dns_subdomain("gpt-4.1"));
        assert!(is_dns_subdomain("qwen3-32b"));
        assert!(!is_dns_subdomain("a..b"));
        assert!(!is_dns_subdomain(".a"));
        assert!(!is_dns_subdomain(&format!("{}.b", "a".repeat(253))));
    }

    #[test]
    fn label_keys_and_values() {
        let mut e = Errors::default();
        check_label_key(&mut e, "k", "team");
        check_label_key(&mut e, "k", "mola.dev/tier");
        check_label_value(&mut e, "v", "");
        check_label_value(&mut e, "v", "Prod_1");
        assert!(e.into_result().is_ok());

        let mut e = Errors::default();
        check_label_key(&mut e, "k1", "/x");
        check_label_key(&mut e, "k2", "UPPER.prefix/x");
        check_label_value(&mut e, "v1", "-x");
        assert_eq!(e.into_result().unwrap_err().errors.len(), 3);
    }
}
