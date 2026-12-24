//! Stream-message state parsers: api-retry / runtime-session. Mirrors
//! upstream's `agent-sdk/src/bridge/state_parsing.ts`.

use serde_json::{Map, Value};

use forge_primitives::{ApiRetryError, RuntimeSessionState};

// JSON walking helpers.

fn number_field(record: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(v) = record.get(*key).and_then(Value::as_f64)
            && v.is_finite()
        {
            return Some(v);
        }
    }
    None
}

/// Deserialize a wire-string enum variant from an optional JSON
/// value. Returns `None` for missing field, wrong JSON type, or
/// unrecognised variant - the three failure modes share a single
/// drop path. Each enum carries `#[serde(rename_all = "snake_case")]`
/// so this is just the typed wrapper.
fn parse_enum<T: serde::de::DeserializeOwned>(value: Option<&Value>) -> Option<T> {
    serde_json::from_value(value?.clone()).ok()
}

pub fn parse_runtime_session_state(value: Option<&Value>) -> Option<RuntimeSessionState> {
    parse_enum(value)
}

/// Reads a numeric field as `u64`, returning `None` when the field
/// is missing or its value is outside `[0, u64::MAX)` (note the open
/// upper bound - see the body comment). Out-of-range drops emit a
/// debug breadcrumb so a misbehaving CLI is observable.
///
/// `as u64` saturates rather than fails on out-of-range floats, so
/// the explicit guard runs BEFORE the cast. The `>=` upper bound
/// rejects `u64::MAX as f64` itself (which equals `2^64`, one past
/// the largest representable u64) along with everything above.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
fn parse_clamped_u64(message: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    let v = number_field(message, keys)?;
    if v < 0.0 || v >= u64::MAX as f64 {
        tracing::debug!(
            target: crate::logging::targets::BRIDGE_LIFECYCLE,
            raw = v,
            keys = ?keys,
            "dropping numeric field - value outside u64 range",
        );
        return None;
    }
    Some(v as u64)
}

/// Optional sibling of [`parse_clamped_u64`] for u16-sized fields
/// (status codes). Field-absent is silent (`None`); out-of-range
/// value logs at debug and returns `None`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
fn parse_clamped_u16_optional(message: &Map<String, Value>, keys: &[&str]) -> Option<u16> {
    let v = number_field(message, keys)?;
    if v < 0.0 || v > f64::from(u16::MAX) {
        // u16::MAX as f64 is exactly representable, so `>` (rather
        // than `>=` like the u64 sibling) suffices here.
        tracing::debug!(
            target: crate::logging::targets::BRIDGE_LIFECYCLE,
            raw = v,
            keys = ?keys,
            "dropping status field - value outside u16 range",
        );
        return None;
    }
    Some(v as u16)
}

fn parse_api_retry_error(value: Option<&Value>) -> ApiRetryError {
    let raw = value.and_then(Value::as_str).unwrap_or("unknown");
    match raw {
        "authentication_failed" => ApiRetryError::AuthenticationFailed,
        "billing_error" => ApiRetryError::BillingError,
        "rate_limit" => ApiRetryError::RateLimit,
        "invalid_request" => ApiRetryError::InvalidRequest,
        "server_error" => ApiRetryError::ServerError,
        "max_output_tokens" => ApiRetryError::MaxOutputTokens,
        "overloaded" => ApiRetryError::Overloaded,
        _ => ApiRetryError::Unknown(raw.to_owned()),
    }
}

/// Mirrors upstream's `buildApiRetryUpdate(message)`. Returns a typed
/// `ApiRetryUpdate` when all three required numeric fields parse
/// correctly.
///
/// Out-of-range values (negative or above `u64::MAX as f64` for
/// the count fields, above `u16::MAX as f64` for the status field)
/// are dropped via `parse_clamped_u64` / `parse_clamped_u16_optional`
/// rather than allowed to saturate silently. `f64::is_finite()`
/// upstream filters NaN/inf, so the helpers only see finite values
/// to guard.
pub fn build_api_retry_update(
    message: &Map<String, Value>,
) -> Option<forge_primitives::ApiRetryUpdate> {
    let attempt = parse_clamped_u64(message, &["attempt"])?;
    let max_retries = parse_clamped_u64(message, &["max_retries", "maxRetries"])?;
    let retry_delay_ms = parse_clamped_u64(message, &["retry_delay_ms", "retryDelayMs"])?;
    let error_status = parse_clamped_u16_optional(message, &["error_status", "errorStatus"]);
    let error = parse_api_retry_error(message.get("error"));

    Some(forge_primitives::ApiRetryUpdate {
        attempt,
        max_retries,
        retry_delay_ms,
        error_status,
        error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn api_retry_error_falls_back_to_unknown() {
        assert!(matches!(parse_api_retry_error(None), ApiRetryError::Unknown(_)));
        assert!(matches!(
            parse_api_retry_error(Some(&json!("rate_limit"))),
            ApiRetryError::RateLimit
        ));
    }

    #[test]
    fn api_retry_update_requires_three_numeric_fields() {
        let map: Map<String, Value> =
            serde_json::from_value(json!({"attempt": 1.0, "max_retries": 5.0})).unwrap();
        assert!(build_api_retry_update(&map).is_none());

        let map: Map<String, Value> = serde_json::from_value(json!({
            "attempt": 1.0,
            "max_retries": 5.0,
            "retry_delay_ms": 1000.0,
            "error": "rate_limit",
            "error_status": 429.0,
        }))
        .unwrap();
        let u = build_api_retry_update(&map).expect("update built");
        assert_eq!(u.attempt, 1);
        assert_eq!(u.max_retries, 5);
        assert_eq!(u.retry_delay_ms, 1000);
        assert_eq!(u.error_status, Some(429));
        assert!(matches!(u.error, ApiRetryError::RateLimit));
    }

    #[test]
    fn api_retry_update_drops_out_of_range_status_and_huge_counts() {
        // u16 status above max - drop to None.
        let map: Map<String, Value> = serde_json::from_value(json!({
            "attempt": 1.0,
            "max_retries": 5.0,
            "retry_delay_ms": 1000.0,
            "error_status": 70_000.0,
        }))
        .unwrap();
        let u = build_api_retry_update(&map).expect("update built");
        assert_eq!(u.error_status, None);

        // Negative status - drop to None.
        let map: Map<String, Value> = serde_json::from_value(json!({
            "attempt": 1.0,
            "max_retries": 5.0,
            "retry_delay_ms": 1000.0,
            "error_status": -1.0,
        }))
        .unwrap();
        let u = build_api_retry_update(&map).expect("update built");
        assert_eq!(u.error_status, None);

        // u64 count above max - required field, whole update drops.
        let map: Map<String, Value> = serde_json::from_value(json!({
            "attempt": 1e30,
            "max_retries": 5.0,
            "retry_delay_ms": 1000.0,
        }))
        .unwrap();
        assert!(build_api_retry_update(&map).is_none());

        // Negative required count - whole update drops.
        let map: Map<String, Value> = serde_json::from_value(json!({
            "attempt": -1.0,
            "max_retries": 5.0,
            "retry_delay_ms": 1000.0,
        }))
        .unwrap();
        assert!(build_api_retry_update(&map).is_none());

        // Boundary case: `u64::MAX as f64` rounds to exactly 2^64
        // (one past representable). The `>=` upper-bound rejects it;
        // a `>` would let it through and silent-saturate to u64::MAX.
        #[allow(clippy::cast_precision_loss)]
        let boundary = u64::MAX as f64;
        let map: Map<String, Value> = serde_json::from_value(json!({
            "attempt": boundary,
            "max_retries": 5.0,
            "retry_delay_ms": 1000.0,
        }))
        .unwrap();
        assert!(build_api_retry_update(&map).is_none());
    }
}
