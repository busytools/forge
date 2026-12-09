pub use forge_primitives::TurnErrorClass;

pub fn classify_turn_error(input: &str) -> TurnErrorClass {
    let lower = input.to_ascii_lowercase();
    if looks_like_plan_limit_error_lower(&lower) {
        TurnErrorClass::PlanLimit
    } else if looks_like_auth_required_error_lower(&lower) {
        TurnErrorClass::AuthRequired
    } else if looks_like_internal_error_lower(&lower) {
        TurnErrorClass::Internal
    } else {
        TurnErrorClass::Other
    }
}

fn looks_like_plan_limit_error_lower(lower: &str) -> bool {
    [
        "rate limit",
        "rate-limit",
        "max turns",
        "max turn",
        "max budget",
        "quota",
        "plan limit",
        "plan-limit",
        "429",
        "too many requests",
        "usage limit",
        "insufficient quota",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn looks_like_auth_required_error_lower(lower: &str) -> bool {
    let any = [
        "/login",
        "auth required",
        "authentication failed",
        "authentication_failed",
        "authentication required",
        "please log in",
        "login required",
        "not authenticated",
        "unauthenticated",
        "unauthorized",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    // The 401+auth conjunction catches HTTP-shape errors that don't
    // include any of the literal substrings above (e.g. "request
    // returned 401 from auth gateway").
    any || (lower.contains("401") && lower.contains("auth"))
}

fn looks_like_internal_error_lower(lower: &str) -> bool {
    has_internal_error_keywords(lower)
        || looks_like_json_rpc_error_shape(lower)
        || looks_like_xml_error_shape(lower)
}

fn has_internal_error_keywords(lower: &str) -> bool {
    [
        "internal error",
        "agent sdk",
        "claude-agent-sdk",
        "adapter",
        "bridge",
        "json-rpc",
        "rpc",
        "protocol error",
        "transport",
        "handshake failed",
        "session creation failed",
        "connection closed",
        "event channel closed",
        "tool permission request failed",
        "zoderror",
        "invalid_union",
        "bridge command failed",
        "agent stream failed",
        "agent initialization failed",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn looks_like_json_rpc_error_shape(lower: &str) -> bool {
    (lower.contains("\"jsonrpc\"") && lower.contains("\"error\""))
        || lower.contains("\"code\":-32603")
        || lower.contains("\"code\": -32603")
}

fn looks_like_xml_error_shape(lower: &str) -> bool {
    let has_error_node = lower.contains("<error") || lower.contains("<fault");
    let has_detail_node = lower.contains("<message>") || lower.contains("<code>");
    has_error_node && has_detail_node
}

#[cfg(test)]
mod tests {
    use super::{TurnErrorClass, classify_turn_error};

    #[test]
    fn classifies_plan_limit_errors() {
        assert_eq!(classify_turn_error("HTTP 429 Too Many Requests"), TurnErrorClass::PlanLimit);
        assert_eq!(
            classify_turn_error("turn failed: max budget exceeded"),
            TurnErrorClass::PlanLimit
        );
    }

    #[test]
    fn classifies_auth_required_errors() {
        assert_eq!(
            classify_turn_error("authentication failed: please log in"),
            TurnErrorClass::AuthRequired
        );
    }

    /// Locks in the full needle list. A future dedup pass that
    /// drops any of these substrings would silently regress
    /// auth-required classification - assert the matrix end-to-end.
    #[test]
    fn auth_required_covers_all_consolidated_needles() {
        for s in [
            // Underscore form (typical CLI emit).
            "authentication_failed: token expired",
            // Space form of the same needle.
            "authentication failed mid-request",
            // Bare "unauthenticated" form.
            "the request is unauthenticated",
            // Substring "authentication required".
            "tool authentication required to continue",
            // Bare "auth required" form (shorter than "authentication required").
            "auth required for this endpoint",
            // "not authenticated" sentence form.
            "client is not authenticated yet",
            // Conjunctive 401 + auth check (HTTP-shape error).
            "got 401 from /auth endpoint",
            // Pre-existing needles (regression-protection).
            "/login to continue",
            "please log in",
            "login required",
            "unauthorized",
        ] {
            assert_eq!(
                classify_turn_error(s),
                TurnErrorClass::AuthRequired,
                "expected AuthRequired for {s:?}"
            );
        }
    }

    #[test]
    fn classifies_internal_errors() {
        assert_eq!(
            classify_turn_error(
                r#"{"jsonrpc":"2.0","error":{"code":-32603,"message":"internal rpc fault"}}"#
            ),
            TurnErrorClass::Internal
        );
        assert_eq!(
            classify_turn_error(
                "<error><code>-32603</code><message>Adapter process crashed</message></error>"
            ),
            TurnErrorClass::Internal
        );
    }

    #[test]
    fn classifies_other_errors() {
        assert_eq!(classify_turn_error("turn failed: timeout"), TurnErrorClass::Other);
    }
}
