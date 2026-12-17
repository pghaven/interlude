use validator::{ValidationError, ValidationErrors};

// ---------------------------------------------------------------------------
// Custom validator functions (used with #[validate(custom(function = "..."))])
// ---------------------------------------------------------------------------

/// Validates that a URL string uses the `http` or `https` scheme.
/// For use with `#[validate(custom(function = "validate_http_url"))]`.
pub fn validate_http_url(url: &str) -> Result<(), ValidationError> {
    if url.starts_with("http://") || url.starts_with("https://") {
        Ok(())
    } else {
        let mut e = ValidationError::new("url_scheme");
        e.message = Some("must be an http or https URL".into());
        Err(e)
    }
}

// ---------------------------------------------------------------------------
// Error formatting
// ---------------------------------------------------------------------------

/// Convert `validator::ValidationErrors` into a flat list of human-readable strings.
/// Format: `"field_name: message"` or `"field_name: invalid value"` when no message.
pub fn format_validation_errors(errors: ValidationErrors) -> Vec<String> {
    errors
        .field_errors()
        .into_iter()
        .flat_map(|(field, errs)| {
            errs.iter().map(move |err| {
                let msg = err.message.as_deref().unwrap_or("invalid value");
                format!("{field}: {msg}")
            })
        })
        .collect()
}

/// Validate a request struct and convert any errors into a flat string list.
/// Convenience wrapper for handler code:
///   `check(&body).map_err(AppError::Validation)?;`
pub fn check<T: validator::Validate>(req: &T) -> Result<(), Vec<String>> {
    req.validate().map_err(format_validation_errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use validator::Validate;

    // --- validate_http_url ---

    #[test]
    fn http_url_is_valid() {
        assert!(validate_http_url("http://example.com/feed.xml").is_ok());
    }

    #[test]
    fn https_url_is_valid() {
        assert!(validate_http_url("https://example.com/feed.xml").is_ok());
    }

    #[test]
    fn ftp_url_is_invalid() {
        assert!(validate_http_url("ftp://example.com/file").is_err());
    }

    #[test]
    fn empty_string_is_invalid() {
        assert!(validate_http_url("").is_err());
    }

    #[test]
    fn bare_domain_is_invalid() {
        assert!(validate_http_url("example.com/feed").is_err());
    }

    // --- format_validation_errors and check ---

    #[derive(Deserialize, Validate)]
    struct SampleRequest {
        #[validate(range(min = 1, max = 500))]
        size: i32,

        #[validate(length(min = 1, max = 100))]
        name: String,
    }

    #[test]
    fn check_returns_ok_for_valid_request() {
        let req = SampleRequest {
            size: 25,
            name: "My Playlist".to_string(),
        };
        assert!(check(&req).is_ok());
    }

    #[test]
    fn check_returns_errors_for_invalid_fields() {
        let req = SampleRequest {
            size: 0,
            name: String::new(),
        };
        let errs = check(&req).unwrap_err();
        assert!(!errs.is_empty());
        assert_eq!(
            errs.len(),
            2,
            "expected one error per failing field, got: {errs:?}"
        );
    }

    #[test]
    fn error_strings_include_field_name() {
        let req = SampleRequest {
            size: 9999,
            name: "ok".to_string(),
        };
        let errs = check(&req).unwrap_err();
        assert_eq!(errs.len(), 1);
        assert!(
            errs[0].contains("size"),
            "error message must name the failing field: {}",
            errs[0]
        );
    }
}
