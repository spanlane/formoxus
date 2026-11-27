#![forbid(unsafe_code)]

//! `formoxus` — headless, statically typed Dioxus `0.8` facade over [`formcore`].
//!
//! Targets both Web WASM and Blitz Native with zero `web-sys`, zero `tokio`, and zero
//! `VirtualDom` usage in library code.

pub mod handles;
pub mod hooks;
pub mod reactivity;
pub mod runtime;
pub mod submit;
pub mod tasks;

pub use formcore;
pub use formcore::{
    AccessorStepTag, AnyDraft, AsyncValidationStart, AsyncValidationToken,
    CapturedCollectionAddressing, CollectionAddressing, CollectionItemId, CollectionPath,
    CollectionRegistry, CollectionState, DiagnosticRouteProvenance, DirtySet,
    EnumerableStaticFields, ErrorSource, ExternalPathSchema, ExternalPathSegment, FieldDirtyFlags,
    FieldIdentity, FieldKey, FieldMeta, FieldPath, FieldStore, Form as FormModel, FormCore,
    FormEffect, FormEffects, FormError, FormValidatorContext, FormValidatorStatus, IdentitySegment,
    ItemPath, LinkPropagationLimits, OwnedExternalPathSegment, RawDraftEntry, RawDraftValue,
    ResolvedDiagnosticTarget, RevalidateTrigger, SiblingLinkRule, StaticFieldEntry, SubmissionId,
    SubmissionOutcome, SubmissionSnapshot, SubmitBlocker, SubmitDecision, SubmitErrors,
    SubmitIntent, SubmitTransition, TargetResolutionFailure, ValidationEvent, ValidationLogic,
    ValidationTarget, ValidationTrigger, ValidatorId,
};
#[cfg(feature = "serde")]
pub use formcore::FormStateSnapshot;
pub use formcore_derive::Form;

pub use crate::handles::{
    CollectionHandle, CollectionItemHandle, FieldHandle, FormHandle, ItemFieldHandle,
};
pub use crate::hooks::{
    FormProvider, FormProviderComponentBuilder, FormProviderProps, FormProviderPropsBuilder,
    try_use_form_context, use_field_listener, use_form, use_form_context, use_form_provider,
    use_form_with, use_form_with_error, use_form_with_spawner, use_identity_listener,
};
pub use crate::reactivity::{FieldReactivity, FormReactivity};
pub use crate::runtime::{FormRuntime, ListenerId, NamespaceId};
pub use crate::submit::ManagedSubmitResult;
pub use crate::tasks::{BoxFuture, DioxusTaskRunner, InlineTestSpawner, TaskHandleId, TaskSpawner};

/// Convenience prelude exporting the primary `formoxus` hooks, handles, and `formcore` types.
pub mod prelude {
    pub use crate::{
        AsyncValidationStart, CollectionHandle, CollectionItemHandle, CollectionItemId, ErrorSource,
        ExternalPathSchema, FieldHandle, FieldIdentity, FieldPath, Form, FormCore, FormError,
        FormHandle, FormModel, FormProvider, FormValidatorContext, ItemFieldHandle, ItemPath,
        ManagedSubmitResult, RevalidateTrigger, SubmissionId, SubmissionOutcome,
        SubmissionSnapshot, SubmitBlocker, SubmitErrors, SubmitIntent, ValidationEvent,
        ValidationLogic, ValidationTarget, ValidationTrigger, ValidatorId, try_use_form_context,
        use_field_listener, use_form, use_form_context, use_form_provider, use_form_with,
        use_form_with_error, use_identity_listener,
    };
}
