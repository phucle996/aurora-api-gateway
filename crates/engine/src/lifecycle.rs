//! Request Lifecycle & Plugin Extension Contracts (`crate::lifecycle`).
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────────────────────┐
//! │                          FLAT REQUEST SERVING LIFECYCLE                                 │
//! ├─────────────────────────────────────────────────────────────────────────────────────────┤
//! │  ACCEPT ──► DECODE ──► PRE_ROUTE ──► ROUTE ──► PRE_UPSTREAM ──► UPSTREAM ──► POST_RESP  │
//! │                           │                        │                            │       │
//! │                           ▼                        ▼                            ▼       │
//! │                      [L7 Hooks]               [L7 Hooks]                   [L7 Hooks]   │
//! │                           │                        │                            │       │
//! │                           └──► Action::{ Continue, Respond, Status, Delay } ◄───┘       │
//! └─────────────────────────────────────────────────────────────────────────────────────────┘
//! ```

use std::future::Future;
use std::time::Duration;

use crate::{context::RequestContext, l7::response::LocalResponse, lut::InternalStatus};

/// A phase in the Aurora request lifecycle.
///
/// Not every lifecycle phase is hookable. `PreRoute`, `PreUpstream`,
/// and `PostResponse` are the primary extension points for plugins.
///
/// The remaining phases are controlled by the data-plane engine itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// A new L4 connection has been accepted.
    Accept,

    /// Transport/protocol data is being decoded into a request model.
    Decode,

    /// Request-level policy is evaluated before route matching.
    ///
    /// Typical hooks:
    /// - authentication
    /// - client IP access control
    /// - rate limiting
    /// - request normalization
    PreRoute,

    /// The router determines which configured route matches the request.
    Route,

    /// Request-level policy is evaluated after routing and before
    /// sending the request to the selected upstream.
    ///
    /// Typical hooks:
    /// - WAF
    /// - route-specific authorization
    /// - header mutation
    /// - upstream policy
    PreUpstream,

    /// The request is executed against the selected upstream.
    Upstream,

    /// The upstream response has been received and can be processed
    /// before encoding it back to the client.
    ///
    /// Typical hooks:
    /// - security headers
    /// - response transformation
    /// - access logging
    /// - response metrics
    PostResponse,
}

impl Phase {
    /// Returns `true` when the phase accepts L7 hooks.
    #[inline]
    pub const fn is_l7_hook_phase(self) -> bool {
        matches!(
            self,
            Self::PreRoute | Self::PreUpstream | Self::PostResponse
        )
    }

    /// Returns `true` when the phase is controlled by the core
    /// data-plane processing rather than a plugin.
    #[inline]
    pub const fn is_engine_phase(self) -> bool {
        matches!(
            self,
            Self::Accept | Self::Decode | Self::Route | Self::Upstream
        )
    }
}

/// Bounded execution authority returned by L7 plugin hooks.
///
/// # Architectural Invariant: Finite Extension Authority
/// Hooks in Aurora Edge do not have raw access to network sockets, background loops,
/// or connection pools. They are strictly bounded to this finite state machine:
///
/// 1. `Continue`: Advances the request to the subsequent hook or pipeline phase.
/// 2. `Respond(LocalResponse)`: Short-circuits immediately with an explicit, caller-provided
///    HTTP response. Used when a plugin supplies explicit status and body while response
///    headers are queued in `req.headers` via `HEADER_FLAG_BYPASS`.
/// 3. `Status(InternalStatus)`: Protocol-agnostic internal status code (`1 byte`).
///    Outer protocol pipelines map [`InternalStatus`] into protocol-native external wire
///    responses, emit `HEADER_FLAG_BYPASS` directives from `HeaderView`, and record this
///    status directly in observability telemetry.
/// 4. `Delay { duration, and_then }`: Non-blocking asynchronous sleep (used for chaos fault
///    injection / artificial latency) before evaluating the boxed `and_then` action.
///
/// # Memory Layout
/// `and_then` is boxed inside `Delay` to ensure that `Action` remains small and cacheline-friendly
/// across the 99.9% non-delay request path.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Action {
    /// Continue processing the request with the next hook or phase.
    Continue,

    /// Stop the normal lifecycle and return a response directly
    /// to the client.
    Respond(LocalResponse),

    /// Stop processing with an internal status code.
    ///
    /// Outer protocol pipelines translate [`InternalStatus`] into a client-facing
    /// protocol response while preserving bypass-flagged header directives.
    Status(InternalStatus),

    /// Delay execution for the specified duration before continuing with `and_then`.
    Delay {
        duration: Duration,
        and_then: Box<Action>,
    },
}

impl Action {
    /// Constructs a `Continue` action.
    #[inline]
    pub const fn r#continue() -> Self {
        Self::Continue
    }

    /// Constructs a `Delay` action that pauses execution non-blocking for `duration`
    /// before evaluating `and_then`.
    #[inline]
    pub fn delay(duration: Duration, and_then: Action) -> Self {
        Self::Delay {
            duration,
            and_then: Box::new(and_then),
        }
    }

    /// Constructs a `Respond` action with the given local HTTP response.
    #[inline]
    pub fn respond(response: LocalResponse) -> Self {
        Self::Respond(response)
    }

    /// Constructs a `Status` action with the given canonical internal status code.
    #[inline]
    pub const fn status(status: InternalStatus) -> Self {
        Self::Status(status)
    }

    /// Returns `true` when processing should continue.
    #[inline]
    pub const fn is_continue(&self) -> bool {
        matches!(self, Self::Continue)
    }

    /// Returns `true` when the hook produced a direct response.
    #[inline]
    pub const fn is_response(&self) -> bool {
        matches!(self, Self::Respond(_))
    }

    /// Returns `true` when the hook terminated processing with an [`InternalStatus`].
    #[inline]
    pub const fn is_status(&self) -> bool {
        matches!(self, Self::Status(_))
    }

    /// Returns `true` when the action requires a delay before proceeding.
    #[inline]
    pub const fn is_delay(&self) -> bool {
        matches!(self, Self::Delay { .. })
    }
}

/// L7 plugin extension point.
///
/// Implementations are provided by crates such as `aurora-plugin`.
///
/// The hook receives a mutable [`RequestContext`] so it can inspect
/// the request and update request state, but it does not own or
/// orchestrate the complete request lifecycle.
pub trait Hook: Send + Sync {
    /// Returns a stable name for the hook.
    ///
    /// This is useful for configuration, debugging, metrics,
    /// tracing, and administration APIs.
    fn name(&self) -> &'static str;

    /// Executes the hook against the current request context.
    fn handle(&self, ctx: &mut RequestContext) -> impl Future<Output = Action> + Send;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookPhase {
    /// Runs before route matching.
    PreRoute,

    /// Runs after route selection and before upstream execution.
    PreUpstream,

    /// Runs after an upstream response is received.
    PostResponse,
}

impl HookPhase {
    /// Maps the hook phase to the corresponding lifecycle phase.
    #[inline]
    pub const fn lifecycle_phase(self) -> Phase {
        match self {
            Self::PreRoute => Phase::PreRoute,
            Self::PreUpstream => Phase::PreUpstream,
            Self::PostResponse => Phase::PostResponse,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::StatusCode;

    #[test]
    fn test_phase_properties() {
        assert!(Phase::PreRoute.is_l7_hook_phase());
        assert!(Phase::PreUpstream.is_l7_hook_phase());
        assert!(Phase::PostResponse.is_l7_hook_phase());
        assert!(!Phase::Route.is_l7_hook_phase());
        assert!(Phase::Route.is_engine_phase());

        assert_eq!(HookPhase::PreRoute.lifecycle_phase(), Phase::PreRoute);
        assert_eq!(HookPhase::PreUpstream.lifecycle_phase(), Phase::PreUpstream);
        assert_eq!(
            HookPhase::PostResponse.lifecycle_phase(),
            Phase::PostResponse
        );
    }

    #[test]
    fn test_action_constructors_and_inspectors() {
        let c = Action::r#continue();
        assert!(c.is_continue());
        assert!(!c.is_response());
        assert!(!c.is_status());

        let r = Action::respond(LocalResponse::empty(StatusCode::OK));
        assert!(!r.is_continue());
        assert!(r.is_response());
        assert!(!r.is_status());

        let st = Action::status(InternalStatus::Forbidden);
        assert!(!st.is_continue());
        assert!(!st.is_response());
        assert!(st.is_status());
        assert!(!st.is_delay());

        let d = Action::delay(Duration::from_millis(100), Action::r#continue());
        assert!(!d.is_continue());
        assert!(!d.is_response());
        assert!(!d.is_status());
        assert!(d.is_delay());
    }
}
