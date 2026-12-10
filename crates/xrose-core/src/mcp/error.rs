use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpErrorCode {
    InvalidRequest,
    Unauthorized,
    Forbidden,
    PrivacyRestricted,
    OwnerUnavailable,
    OwnerConflict,
    NotFound,
    StaleRevision,
    StaleCursor,
    PlanExpired,
    IdempotencyConflict,
    UnsupportedTransaction,
    ValidationFailed,
    ApplyFailed,
    RollbackTriggered,
    ConfirmationRequired,
    RateLimited,
    PayloadTooLarge,
    Busy,
    Unsupported,
    RequiresLocalSetup,
    GroupInUse,
    OutcomeUnknown,
    InternalError,
}

impl McpErrorCode {
    pub const fn default_retryable(self) -> bool {
        matches!(
            self,
            Self::Busy
                | Self::RateLimited
                | Self::OwnerUnavailable
                | Self::OutcomeUnknown
                | Self::InternalError
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpError {
    pub code: McpErrorCode,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl McpError {
    pub fn new(code: McpErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: code.default_retryable(),
            object_uri: None,
            field: None,
            retry_after_ms: None,
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn with_object_uri(mut self, uri: impl Into<String>) -> Self {
        self.object_uri = Some(uri.into());
        self
    }

    pub fn with_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }

    pub fn with_retry_after_ms(mut self, ms: u64) -> Self {
        self.retry_after_ms = Some(ms);
        self
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::InvalidRequest, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::Unauthorized, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::Forbidden, message)
    }

    pub fn privacy_restricted(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::PrivacyRestricted, message)
    }

    pub fn owner_unavailable(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::OwnerUnavailable, message)
    }

    pub fn owner_conflict(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::OwnerConflict, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::NotFound, message)
    }

    pub fn stale_revision(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::StaleRevision, message)
    }

    pub fn stale_cursor(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::StaleCursor, message)
    }

    pub fn plan_expired(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::PlanExpired, message)
    }

    pub fn idempotency_conflict(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::IdempotencyConflict, message)
    }

    pub fn unsupported_transaction(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::UnsupportedTransaction, message)
    }

    pub fn validation_failed(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::ValidationFailed, message)
    }

    pub fn apply_failed(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::ApplyFailed, message)
    }

    pub fn rollback_triggered(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::RollbackTriggered, message)
    }

    pub fn confirmation_required(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::ConfirmationRequired, message)
    }

    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::RateLimited, message).with_retry_after_ms(5_000)
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::PayloadTooLarge, message)
    }

    pub fn busy(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::Busy, message).with_retry_after_ms(500)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::Unsupported, message)
    }

    pub fn requires_local_setup(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::RequiresLocalSetup, message)
    }

    pub fn group_in_use(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::GroupInUse, message)
    }

    pub fn outcome_unknown(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::OutcomeUnknown, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(McpErrorCode::InternalError, message)
    }

    pub fn to_structured_error(&self) -> Value {
        let mut err = serde_json::Map::new();
        err.insert("code".into(), json!(self.code));
        err.insert("message".into(), json!(self.message));
        err.insert("retryable".into(), json!(self.retryable));
        if let Some(uri) = &self.object_uri {
            err.insert("object_uri".into(), json!(uri));
        }
        if let Some(field) = &self.field {
            err.insert("field".into(), json!(field));
        }
        if let Some(ms) = self.retry_after_ms {
            err.insert("retry_after_ms".into(), json!(ms));
        }
        if let Some(details) = &self.details {
            err.insert("details".into(), details.clone());
        }
        json!({
            "ok": false,
            "error": Value::Object(err),
        })
    }
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for McpError {}

pub type McpResult<T> = std::result::Result<T, McpError>;
