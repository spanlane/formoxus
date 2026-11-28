#![forbid(unsafe_code)]

//! Dioxus Fullstack submit lifecycle and `ServerFnError` extraction adapters for [`formoxus`].
//!
//! Keeps `formoxus` core free of `web-sys` and `tokio` while providing:
//! - [`ServerSubmitOutcome<S, R>`]: typed server payload separating accepted responses (`S`) from
//!   application-level rejections (`R`).
//! - [`FullstackSubmitResult<S, E>`]: high-level submit outcome preserving `S` only when the
//!   submission is accepted without mid-flight cancellation, reset, or unmount.
//! - [`FormHandleFullstackExt`]: extension methods on [`FormHandle`] delegating the full 4-phase
//!   submission lifecycle directly to [`FormHandle::submit_with_intent`] and attributing both
//!   server rejections and transport failures to [`ErrorSource::Server`].
//! - Built-in zero-`vld`-dependency [`VldServerErrorPayload`] wire-format parser.
//! - Dioxus `0.8` [`ServerFnError`] and [`dioxus::CapturedError`] structured extractors (behind
//!   default feature `dioxus-fullstack`), reading enum fields directly and never parsing
//!   `ServerFnError::Display`.

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

use formcore::{ErrorSource, SubmissionOutcome, SubmissionSnapshot, SubmitBlocker, SubmitErrors, SubmitIntent};
use formoxus::{FormHandle, ManagedSubmitResult};
use serde::{Deserialize, Serialize};

#[cfg(feature = "dioxus-fullstack")]
pub use dioxus_fullstack_core::{RequestError, ServerFnError, ServerFnResult};

#[cfg(feature = "vld")]
pub use formcore_vld::{VldDiagnostic, vld_error_to_submit_errors, vld_server_error_to_submit_errors};

/// Server-side outcome for one submitted form value.
///
/// Transport failures stay outside this enum in `Result<ServerSubmitOutcome<S, R>, Failure>`,
/// allowing server functions to return typed success payloads `S` or application rejections `R`
/// while operational failures route through a separate explicit `map_failure` path.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ServerSubmitOutcome<S = (), R = SubmitErrors<String>> {
    /// The server accepted the submission and returned payload `S`.
    Accepted(S),
    /// The server rejected the submission with application-defined rejection details `R`.
    Rejected(R),
}

impl<S, R> ServerSubmitOutcome<S, R> {
    /// Creates an accepted server submit outcome carrying `value`.
    pub const fn accepted(value: S) -> Self {
        Self::Accepted(value)
    }

    /// Creates a rejected server submit outcome carrying `rejection`.
    pub const fn rejected(rejection: R) -> Self {
        Self::Rejected(rejection)
    }

    /// Returns `true` if this outcome is [`Self::Accepted`].
    pub const fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted(_))
    }

    /// Returns `true` if this outcome is [`Self::Rejected`].
    pub const fn is_rejected(&self) -> bool {
        matches!(self, Self::Rejected(_))
    }

    /// Converts this outcome into a standard [`Result<S, R>`].
    pub fn into_result(self) -> Result<S, R> {
        match self {
            Self::Accepted(value) => Ok(value),
            Self::Rejected(rejection) => Err(rejection),
        }
    }
}

impl<S, R> From<Result<S, R>> for ServerSubmitOutcome<S, R> {
    fn from(value: Result<S, R>) -> Self {
        match value {
            Ok(accepted) => Self::Accepted(accepted),
            Err(rejection) => Self::Rejected(rejection),
        }
    }
}

/// High-level result returned by [`FormHandleFullstackExt::submit_server_fn`] and
/// [`FormHandleFullstackExt::submit_server_fn_with_intent`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FullstackSubmitResult<S, E = String> {
    /// Submission succeeded and the server returned payload `S`.
    Accepted(S),
    /// Submission was rejected with structured errors attributed to `source`.
    Rejected {
        /// Error source (`ErrorSource::Server` for server rejections and transport failures).
        source: ErrorSource,
        /// Structured errors applied to the form.
        errors: SubmitErrors<E>,
    },
    /// Submission was blocked before invoking the server function (e.g. `AlreadySubmitting`,
    /// `ParseErrors`, `ValidationErrors`, `PendingAsyncValidation`).
    Blocked(Vec<SubmitBlocker>),
    /// Submission was cancelled (mid-flight `reset()`, owner unmount, draft mutation during
    /// pending async validation, or future drop). Any server payload `S` is discarded.
    Cancelled,
}

impl<S, E> FullstackSubmitResult<S, E> {
    /// Returns `true` when this result is [`Self::Accepted`].
    pub const fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted(_))
    }

    /// Returns `true` when this result is [`Self::Rejected`].
    pub const fn is_rejected(&self) -> bool {
        matches!(self, Self::Rejected { .. })
    }

    /// Returns `true` when this result is [`Self::Blocked`].
    pub const fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked(_))
    }

    /// Returns `true` when this result is [`Self::Cancelled`].
    pub const fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// Consumes this result and returns the server success payload `S`, if accepted.
    pub fn into_accepted(self) -> Option<S> {
        match self {
            Self::Accepted(value) => Some(value),
            _ => None,
        }
    }

    /// Borrows the server success payload `S`, if accepted.
    pub const fn accepted(&self) -> Option<&S> {
        match self {
            Self::Accepted(value) => Some(value),
            _ => None,
        }
    }
}

/// Dioxus Fullstack submit lifecycle helpers for [`FormHandle`].
pub trait FormHandleFullstackExt<M, E> {
    /// Runs managed async form submission with [`SubmitIntent::Default`] against a
    /// server-function-shaped async operation.
    ///
    /// Delegates all lifecycle invariants (4-phase borrow-drop, `AlreadySubmitting` guard,
    /// debounced async validation flush, drop-cancellation, and `submit_generation` reset/unmount
    /// guards) directly to [`FormHandle::submit_with_intent`]. Both `Ok(Rejected(r))` and
    /// `Err(failure)` are attributed to [`ErrorSource::Server`].
    fn submit_server_fn<S, R, Outcome, Failure, Call, Fut, MapRejection, MapFailure>(
        &self,
        call: Call,
        map_rejection: MapRejection,
        map_failure: MapFailure,
    ) -> impl Future<Output = FullstackSubmitResult<S, E>>
    where
        M: Clone + 'static,
        E: Clone + 'static,
        S: 'static,
        Call: FnOnce(SubmissionSnapshot<M, SubmitIntent>) -> Fut,
        Fut: Future<Output = Result<Outcome, Failure>>,
        Outcome: Into<ServerSubmitOutcome<S, R>>,
        MapRejection: FnOnce(R) -> SubmitErrors<E>,
        MapFailure: FnOnce(Failure) -> SubmitErrors<E>;

    /// Runs managed async form submission with a caller-supplied `intent` against a
    /// server-function-shaped async operation.
    fn submit_server_fn_with_intent<
        Intent,
        S,
        R,
        Outcome,
        Failure,
        Call,
        Fut,
        MapRejection,
        MapFailure,
    >(
        &self,
        intent: Intent,
        call: Call,
        map_rejection: MapRejection,
        map_failure: MapFailure,
    ) -> impl Future<Output = FullstackSubmitResult<S, E>>
    where
        M: Clone + 'static,
        E: Clone + 'static,
        Intent: Clone + 'static,
        S: 'static,
        Call: FnOnce(SubmissionSnapshot<M, Intent>) -> Fut,
        Fut: Future<Output = Result<Outcome, Failure>>,
        Outcome: Into<ServerSubmitOutcome<S, R>>,
        MapRejection: FnOnce(R) -> SubmitErrors<E>,
        MapFailure: FnOnce(Failure) -> SubmitErrors<E>;

    /// Convenience helper over [`Self::submit_server_fn`] when the server rejection payload is
    /// already [`SubmitErrors<E>`].
    fn submit_server_fn_errors<S, Outcome, Failure, Call, Fut, MapFailure>(
        &self,
        call: Call,
        map_failure: MapFailure,
    ) -> impl Future<Output = FullstackSubmitResult<S, E>>
    where
        M: Clone + 'static,
        E: Clone + 'static,
        S: 'static,
        Call: FnOnce(SubmissionSnapshot<M, SubmitIntent>) -> Fut,
        Fut: Future<Output = Result<Outcome, Failure>>,
        Outcome: Into<ServerSubmitOutcome<S, SubmitErrors<E>>>,
        MapFailure: FnOnce(Failure) -> SubmitErrors<E>;

    /// Convenience helper over [`Self::submit_server_fn_with_intent`] when the server rejection
    /// payload is already [`SubmitErrors<E>`].
    fn submit_server_fn_errors_with_intent<Intent, S, Outcome, Failure, Call, Fut, MapFailure>(
        &self,
        intent: Intent,
        call: Call,
        map_failure: MapFailure,
    ) -> impl Future<Output = FullstackSubmitResult<S, E>>
    where
        M: Clone + 'static,
        E: Clone + 'static,
        Intent: Clone + 'static,
        S: 'static,
        Call: FnOnce(SubmissionSnapshot<M, Intent>) -> Fut,
        Fut: Future<Output = Result<Outcome, Failure>>,
        Outcome: Into<ServerSubmitOutcome<S, SubmitErrors<E>>>,
        MapFailure: FnOnce(Failure) -> SubmitErrors<E>;
}

impl<M, E> FormHandleFullstackExt<M, E> for FormHandle<M, E> {
    fn submit_server_fn<S, R, Outcome, Failure, Call, Fut, MapRejection, MapFailure>(
        &self,
        call: Call,
        map_rejection: MapRejection,
        map_failure: MapFailure,
    ) -> impl Future<Output = FullstackSubmitResult<S, E>>
    where
        M: Clone + 'static,
        E: Clone + 'static,
        S: 'static,
        Call: FnOnce(SubmissionSnapshot<M, SubmitIntent>) -> Fut,
        Fut: Future<Output = Result<Outcome, Failure>>,
        Outcome: Into<ServerSubmitOutcome<S, R>>,
        MapRejection: FnOnce(R) -> SubmitErrors<E>,
        MapFailure: FnOnce(Failure) -> SubmitErrors<E>,
    {
        self.submit_server_fn_with_intent(SubmitIntent::Default, call, map_rejection, map_failure)
    }

    async fn submit_server_fn_with_intent<
        Intent,
        S,
        R,
        Outcome,
        Failure,
        Call,
        Fut,
        MapRejection,
        MapFailure,
    >(
        &self,
        intent: Intent,
        call: Call,
        map_rejection: MapRejection,
        map_failure: MapFailure,
    ) -> FullstackSubmitResult<S, E>
    where
        M: Clone + 'static,
        E: Clone + 'static,
        Intent: Clone + 'static,
        S: 'static,
        Call: FnOnce(SubmissionSnapshot<M, Intent>) -> Fut,
        Fut: Future<Output = Result<Outcome, Failure>>,
        Outcome: Into<ServerSubmitOutcome<S, R>>,
        MapRejection: FnOnce(R) -> SubmitErrors<E>,
        MapFailure: FnOnce(Failure) -> SubmitErrors<E>,
    {
        let accepted_slot: Rc<RefCell<Option<S>>> = Rc::new(RefCell::new(None));
        let slot_for_handler = Rc::clone(&accepted_slot);

        let managed = self
            .submit_with_intent(intent, move |snapshot| async move {
                match call(snapshot).await {
                    Ok(outcome) => match outcome.into() {
                        ServerSubmitOutcome::Accepted(payload) => {
                            *slot_for_handler.borrow_mut() = Some(payload);
                            SubmissionOutcome::Accepted
                        }
                        ServerSubmitOutcome::Rejected(rejection) => {
                            SubmissionOutcome::rejected_server(map_rejection(rejection))
                        }
                    },
                    Err(failure) => SubmissionOutcome::rejected_server(map_failure(failure)),
                }
            })
            .await;

        match managed {
            ManagedSubmitResult::Accepted => match accepted_slot.borrow_mut().take() {
                Some(payload) => FullstackSubmitResult::Accepted(payload),
                None => FullstackSubmitResult::Cancelled,
            },
            ManagedSubmitResult::Rejected { source, errors } => {
                accepted_slot.borrow_mut().take();
                FullstackSubmitResult::Rejected { source, errors }
            }
            ManagedSubmitResult::Blocked(blockers) => {
                accepted_slot.borrow_mut().take();
                FullstackSubmitResult::Blocked(blockers)
            }
            ManagedSubmitResult::Cancelled => {
                accepted_slot.borrow_mut().take();
                FullstackSubmitResult::Cancelled
            }
        }
    }

    fn submit_server_fn_errors<S, Outcome, Failure, Call, Fut, MapFailure>(
        &self,
        call: Call,
        map_failure: MapFailure,
    ) -> impl Future<Output = FullstackSubmitResult<S, E>>
    where
        M: Clone + 'static,
        E: Clone + 'static,
        S: 'static,
        Call: FnOnce(SubmissionSnapshot<M, SubmitIntent>) -> Fut,
        Fut: Future<Output = Result<Outcome, Failure>>,
        Outcome: Into<ServerSubmitOutcome<S, SubmitErrors<E>>>,
        MapFailure: FnOnce(Failure) -> SubmitErrors<E>,
    {
        self.submit_server_fn(call, |errors| errors, map_failure)
    }

    fn submit_server_fn_errors_with_intent<Intent, S, Outcome, Failure, Call, Fut, MapFailure>(
        &self,
        intent: Intent,
        call: Call,
        map_failure: MapFailure,
    ) -> impl Future<Output = FullstackSubmitResult<S, E>>
    where
        M: Clone + 'static,
        E: Clone + 'static,
        Intent: Clone + 'static,
        S: 'static,
        Call: FnOnce(SubmissionSnapshot<M, Intent>) -> Fut,
        Fut: Future<Output = Result<Outcome, Failure>>,
        Outcome: Into<ServerSubmitOutcome<S, SubmitErrors<E>>>,
        MapFailure: FnOnce(Failure) -> SubmitErrors<E>,
    {
        self.submit_server_fn_with_intent(intent, call, |errors| errors, map_failure)
    }
}

// =============================================================================
// Built-in Zero-`vld`-Dependency Wire-Format Payload
// =============================================================================

/// One field-level error entry matching `vld::form::VldFieldError` JSON wire format.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VldFieldErrorPayload {
    /// External field path (e.g. `"email"`, `"items[0].title"`), or empty for root errors.
    pub field: String,
    /// Human-readable diagnostic message.
    pub message: String,
}

/// Wire-format payload matching `vld::form::VldServerError` without depending on `vld`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VldServerErrorPayload {
    /// Top-level error summary message.
    pub message: String,
    /// Per-field validation issues; empty for server-internal errors (`VldServerError::internal`).
    #[serde(default)]
    pub fields: Vec<VldFieldErrorPayload>,
}

impl VldServerErrorPayload {
    /// Converts this payload into [`SubmitErrors<String>`].
    ///
    /// - When `fields` is empty (e.g. `VldServerError::internal(msg)`), routes non-empty
    ///   `message` to `form_errors`.
    /// - When a field entry has an empty `field` string, routes its `message` to `form_errors`.
    /// - Otherwise routes `(field, message)` to `external_path_errors`.
    pub fn to_submit_errors(&self) -> SubmitErrors<String> {
        let mut out = SubmitErrors::new();
        if self.fields.is_empty() {
            if !self.message.is_empty() {
                out.form_errors.push(self.message.clone());
            }
            return out;
        }
        for entry in &self.fields {
            if entry.field.is_empty() {
                out.form_errors.push(entry.message.clone());
            } else {
                out.external_path_errors
                    .push((entry.field.clone(), entry.message.clone()));
            }
        }
        out
    }
}

/// Parses a JSON [`VldServerErrorPayload`] from a pure message string (never `ServerFnError::Display`).
///
/// Attempts direct `serde_json::from_str` first, falling back to an embedded `{...}` slice on
/// `raw` alone when a server prefixed a JSON payload inside its error message string.
pub fn parse_vld_server_error_str(raw: &str) -> Option<VldServerErrorPayload> {
    parse_json_from_message(raw)
}

fn parse_json_from_message<T: serde::de::DeserializeOwned>(raw: &str) -> Option<T> {
    if let Ok(parsed) = serde_json::from_str::<T>(raw) {
        return Some(parsed);
    }
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if start < end {
        serde_json::from_str::<T>(&raw[start..=end]).ok()
    } else {
        None
    }
}

// =============================================================================
// Dioxus 0.8 `ServerFnError` & `CapturedError` Structured Extractors
// =============================================================================

/// Extracts a typed JSON payload `T` directly from [`ServerFnError::ServerError`] enum fields.
///
/// Resolution order:
/// 1. `ServerFnError::ServerError { details: Some(val), .. }` via `serde_json::from_value`.
/// 2. `ServerFnError::ServerError { message, .. }` via direct JSON parsing or `{...}` slice on
///    `message` alone.
///
/// Never parses `ServerFnError::Display` (which appends `(details: {details:#?})` in Dioxus `0.8`).
#[cfg(feature = "dioxus-fullstack")]
pub fn extract_server_error_details<T: serde::de::DeserializeOwned>(
    err: &ServerFnError,
) -> Option<T> {
    let ServerFnError::ServerError {
        message, details, ..
    } = err
    else {
        return None;
    };

    if let Some(val) = details
        && let Ok(parsed) = serde_json::from_value::<T>(val.clone())
    {
        return Some(parsed);
    }

    parse_json_from_message(message)
}

/// Extracts a [`VldServerErrorPayload`] from [`ServerFnError`] enum fields and converts it to
/// [`SubmitErrors<String>`].
#[cfg(feature = "dioxus-fullstack")]
pub fn extract_vld_server_errors(err: &ServerFnError) -> Option<SubmitErrors<String>> {
    extract_server_error_details::<VldServerErrorPayload>(err)
        .map(|payload| payload.to_submit_errors())
}

/// Recovers a borrowed [`ServerFnError`] from a [`dioxus::CapturedError`] via downcast.
#[cfg(feature = "dioxus-fullstack")]
pub fn extract_captured_server_fn_error(err: &dioxus::CapturedError) -> Option<&ServerFnError> {
    err.downcast_ref::<ServerFnError>()
}

/// Recovers and deserializes structured [`ServerFnError`] details from a [`dioxus::CapturedError`].
#[cfg(feature = "dioxus-fullstack")]
pub fn extract_captured_server_error_details<T: serde::de::DeserializeOwned>(
    err: &dioxus::CapturedError,
) -> Option<T> {
    extract_captured_server_fn_error(err).and_then(extract_server_error_details)
}

/// Recovers and converts a [`VldServerErrorPayload`] from a [`dioxus::CapturedError`].
#[cfg(feature = "dioxus-fullstack")]
pub fn extract_captured_vld_server_errors(
    err: &dioxus::CapturedError,
) -> Option<SubmitErrors<String>> {
    extract_captured_server_fn_error(err).and_then(extract_vld_server_errors)
}

/// Converts any [`ServerFnError`] into [`SubmitErrors<String>`] using structured extraction with
/// clean fallback.
///
/// Extraction order:
/// 1. Non-empty [`SubmitErrors<String>`] from `details` or `message`.
/// 2. Non-empty [`VldServerErrorPayload`] from `details` or `message`.
/// 3. Fallback single form error using `message` directly for [`ServerFnError::ServerError`] or
///    `err.to_string()` for transport/request errors.
#[cfg(feature = "dioxus-fullstack")]
pub fn server_fn_error_to_submit_errors(err: &ServerFnError) -> SubmitErrors<String> {
    if let Some(submit_errors) = extract_server_error_details::<SubmitErrors<String>>(err)
        && !submit_errors.is_empty()
    {
        return submit_errors;
    }

    if let Some(vld_errors) = extract_vld_server_errors(err)
        && !vld_errors.is_empty()
    {
        return vld_errors;
    }

    let fallback_message = match err {
        ServerFnError::ServerError { message, .. } if !message.is_empty() => message.clone(),
        _ => err.to_string(),
    };
    SubmitErrors::new().with_form_error(fallback_message)
}

// =============================================================================
// Optional `vld` Direct Bridges (behind `feature = "vld"`)
// =============================================================================

/// Extracts a [`vld::form::VldServerError`] directly from [`ServerFnError::ServerError`] enum
/// fields (`details` or `message`), never parsing `ServerFnError::Display`.
#[cfg(all(feature = "dioxus-fullstack", feature = "vld"))]
pub fn extract_vld_server_error(err: &ServerFnError) -> Option<vld::form::VldServerError> {
    extract_server_error_details::<vld::form::VldServerError>(err)
}

/// Extracts a lossless [`vld::error::VldError`] directly from [`ServerFnError::ServerError`] enum
/// fields (`details` or `message`), never parsing `ServerFnError::Display`.
#[cfg(all(feature = "dioxus-fullstack", feature = "vld"))]
pub fn extract_vld_error(err: &ServerFnError) -> Option<vld::error::VldError> {
    extract_server_error_details::<vld::error::VldError>(err)
}

/// Extracts a lossless [`vld::error::VldError`] from [`ServerFnError`] and resolves its
/// structural `PathSegment`s into [`SubmitErrors<String>`] against `schema` and `addressing`
/// (e.g. `snapshot.addressing` for mid-flight collection reorder safety).
#[cfg(all(feature = "dioxus-fullstack", feature = "vld"))]
pub fn extract_vld_error_submit_errors<A: formcore::CollectionAddressing>(
    err: &ServerFnError,
    schema: &formcore::ExternalPathSchema,
    addressing: &A,
) -> Option<SubmitErrors<String>> {
    extract_vld_error(err).map(|vld_err| {
        formcore_vld::vld_error_to_submit_errors(&vld_err, schema, addressing, |diag| {
            diag.message().to_owned()
        })
    })
}
