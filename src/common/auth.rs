/// Extract the bearer token from a raw `Authorization` header value.
/// Returns `Some("abc123")` for `"Bearer abc123"`, `None` for anything else.
pub fn extract_bearer(authorization_header: Option<&str>) -> Option<&str> {
    authorization_header?.strip_prefix("Bearer ")
}

/// Constant-time string comparison to prevent timing-based token oracle attacks.
/// Returns true only when both strings are identical.
/// Uses XOR folding so the branch predictor cannot short-circuit on mismatch position.
pub fn keys_match(expected: &str, provided: &str) -> bool {
    if expected.len() != provided.len() {
        // Length leak is acceptable: attacker already knows the key format.
        return false;
    }
    expected
        .bytes()
        .zip(provided.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// Load an API key from an environment variable.
/// Panics with an actionable message if the variable is not set or empty — the
/// service must not start without it once auth is enabled.
pub fn require_api_key_from_env(env_var: &str) -> String {
    let val = std::env::var(env_var)
        .unwrap_or_else(|_| panic!("{env_var} must be set — the service cannot start without it"));
    if val.is_empty() {
        panic!("{env_var} must not be empty — set a non-empty API key");
    }
    val
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- extract_bearer ---

    #[test]
    fn extract_bearer_parses_valid_header() {
        assert_eq!(
            extract_bearer(Some("Bearer mytoken123")),
            Some("mytoken123")
        );
    }

    #[test]
    fn extract_bearer_returns_none_for_missing_header() {
        assert_eq!(extract_bearer(None), None);
    }

    #[test]
    fn extract_bearer_returns_none_for_non_bearer_scheme() {
        assert_eq!(extract_bearer(Some("Basic dXNlcjpwYXNz")), None);
    }

    #[test]
    fn extract_bearer_returns_none_for_bare_token() {
        assert_eq!(extract_bearer(Some("mytoken123")), None);
    }

    #[test]
    fn extract_bearer_preserves_token_with_spaces() {
        assert_eq!(extract_bearer(Some("Bearer tok en")), Some("tok en"));
    }

    // --- keys_match ---

    #[test]
    fn keys_match_identical_strings_returns_true() {
        assert!(keys_match("secret-key-abc", "secret-key-abc"));
    }

    #[test]
    fn keys_match_different_strings_returns_false() {
        assert!(!keys_match("secret-key-abc", "secret-key-xyz"));
    }

    #[test]
    fn keys_match_different_lengths_returns_false() {
        assert!(!keys_match("short", "much-longer-key"));
    }

    #[test]
    fn keys_match_empty_strings_returns_true() {
        assert!(keys_match("", ""));
    }

    #[test]
    fn keys_match_one_empty_returns_false() {
        assert!(!keys_match("key", ""));
    }
}
