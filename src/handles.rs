//! `Copy + Clone + PartialEq` Dioxus form, field, collection, and collection-item handles.

use std::fmt;
use std::future::Future;
use std::rc::Rc;
use std::str::FromStr;

use dioxus::core::{ReactiveContext, Subscribers};
use dioxus::signals::{
    BorrowError, CopyValue, Owner, ReadSignal, Readable, ReadableExt, ReadableRef, UnsyncStorage,
};
use formcore::{
    AsyncValidationStart, CollectionItemId, CollectionPath, ErrorSource, ExternalPathSchema,
    FieldDirtyFlags, FieldIdentity, FieldPath, FormCore, FormEffects, FormError, ItemPath,
    SubmissionId, SubmissionOutcome, SubmitBlocker, SubmitTransition, ValidationEvent,
    ValidationLogic, ValidationTarget, ValidationTrigger, ValidatorId,
};

use crate::runtime::{
    CollectionPathKind, CollectionSlot, FieldSlot, FormRuntime, ItemFieldSlot, ListenerId,
    NamespaceId,
};
use crate::tasks::TaskSpawner;

/// `Copy + Clone + PartialEq` handle to a mounted form instance.
///
/// Backed by a single owner-scoped `CopyValue<FormRuntime<M, E>>` and interned [`NamespaceId`].
/// Carries zero trait bounds on `M` and `E` for `Copy`, `Clone`, and `PartialEq`.
pub struct FormHandle<M, E = String> {
    pub(crate) runtime: CopyValue<FormRuntime<M, E>>,
    pub(crate) namespace: NamespaceId,
}

impl<M, E> Copy for FormHandle<M, E> {}

impl<M, E> Clone for FormHandle<M, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, E> PartialEq for FormHandle<M, E> {
    fn eq(&self, other: &Self) -> bool {
        self.namespace == other.namespace && self.runtime == other.runtime
    }
}

impl<M, E> Eq for FormHandle<M, E> {}

impl<M, E> fmt::Debug for FormHandle<M, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormHandle")
            .field("namespace", &self.namespace)
            .finish()
    }
}

impl<M: 'static, E: 'static> FormHandle<M, E> {
    pub(crate) fn new_in_current_scope<S: TaskSpawner>(
        core: FormCore<M, E>,
        spawner: S,
        active: Rc<std::cell::Cell<bool>>,
    ) -> Self {
        let runtime = CopyValue::new(FormRuntime::new_in_current_scope(core, spawner, active));
        Self {
            runtime,
            namespace: NamespaceId::next(),
        }
    }

    pub(crate) fn from_raw(runtime: CopyValue<FormRuntime<M, E>>, namespace: NamespaceId) -> Self {
        Self { runtime, namespace }
    }

    /// Returns this form instance's unique interned [`NamespaceId`].
    pub fn namespace(&self) -> NamespaceId {
        self.namespace
    }

    /// Returns `true` while the owning component is mounted and the form runtime is live.
    pub fn is_active(&self) -> bool {
        self.runtime
            .try_read()
            .is_ok_and(|rt| rt.is_active())
    }

    /// Returns the number of currently tracked async tasks in the underlying [`TaskSpawner`].
    pub fn tracked_task_count(&self) -> usize {
        self.runtime
            .try_read()
            .map(|rt| rt.tasks.borrow().tracked_task_count())
            .unwrap_or(0)
    }

    /// Disposes the owning runtime (called exclusively by owner cleanup in `use_form*`).
    pub(crate) fn dispose_owner(&self) {
        if let Ok(rt) = self.runtime.try_read() {
            rt.dispose_owner();
        }
    }

    /// Returns a deduplicated, `Copy + Clone + PartialEq` [`FieldHandle`] for `path`.
    ///
    /// Repeated calls with structurally equal [`FieldPath`]s return `PartialEq`-equal handles
    /// backed by the same owner-scoped [`FieldSlot`].
    pub fn field<V>(&self, path: FieldPath<M, V>) -> FieldHandle<M, V, E>
    where
        V: Clone + 'static,
    {
        let slot = self
            .runtime
            .try_read()
            .ok()
            .and_then(|rt| rt.get_or_create_field_slot(path));
        FieldHandle { form: *self, slot }
    }

    /// Returns a deduplicated, `Copy + Clone + PartialEq` [`CollectionHandle`] for a top-level
    /// `Vec<I>` field path.
    pub fn collection<I>(&self, path: FieldPath<M, Vec<I>>) -> CollectionHandle<M, I, E>
    where
        I: 'static,
    {
        let slot = self
            .runtime
            .try_read()
            .ok()
            .and_then(|rt| rt.get_or_create_collection_slot(CollectionPathKind::Field(path)));
        CollectionHandle { form: *self, slot }
    }

    /// Returns a cloned snapshot of the current model values, subscribing to whole-form changes.
    pub fn values(&self) -> M
    where
        M: Clone,
    {
        self.try_values()
            .expect("FormHandle::values called after owning form component unmounted")
    }

    /// Fallibly returns a cloned snapshot of the current model values, subscribing to changes.
    ///
    /// Returns `None` cleanly if the owning component has already unmounted.
    pub fn try_values(&self) -> Option<M>
    where
        M: Clone,
    {
        let rt = self.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        rt.reactivity.borrow().subscribe_all_values();
        Some(rt.core.borrow().values().clone())
    }

    /// Peeks at the current model values without subscribing the current reactive context.
    pub fn peek_values(&self) -> Option<M>
    where
        M: Clone,
    {
        let rt = self.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        Some(rt.core.borrow().values().clone())
    }

    /// Sets a typed field value using the 4-phase borrow-drop commit pipeline.
    ///
    /// Clean no-op if the owning component has already unmounted.
    pub fn set_value<V: 'static>(&self, path: &FieldPath<M, V>, value: V)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.set_field(path, value)));
    }

    /// Mutates a typed field value in place using the 4-phase borrow-drop commit pipeline.
    pub fn update_value<V: 'static>(&self, path: &FieldPath<M, V>, update: impl FnOnce(&mut V))
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.update_field(path, update)));
    }

    /// Parses raw text input for `path` with host-neutral parse-error isolation.
    pub fn set_from_str<V: 'static>(
        &self,
        path: &FieldPath<M, V>,
        raw: impl Into<String>,
        parser: impl FnOnce(&str) -> Result<V, E>,
    ) where
        M: Clone,
        E: Clone,
    {
        let _ = self.commit(|core| ((), core.set_raw_text(path, raw, parser)));
    }

    /// Handles a blur event on `target`.
    pub fn blur(&self, target: &FieldIdentity)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.blur_field(target)));
    }

    /// Marks `target` as touched without modifying its value.
    pub fn touch(&self, target: &FieldIdentity)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.touch_field(target)));
    }

    /// Imperatively attaches an error to `target` under `source`.
    pub fn set_error(&self, target: ValidationTarget, source: ErrorSource, error: E)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.set_error(target, source, error)));
    }

    /// Clears errors on `target` matching `source` (or all sources when `None`).
    pub fn clear_error(&self, target: &ValidationTarget, source: Option<ErrorSource>)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.clear_error(target, source)));
    }

    /// Resets the form back to its initial values, cancelling active async tasks and bumping the
    /// submission generation.
    pub fn reset(&self)
    where
        M: Clone,
    {
        if let Ok(rt) = self.runtime.try_read()
            && rt.is_active()
        {
            rt.submit_generation
                .set(rt.submit_generation.get().saturating_add(1));
        }
        let _ = self.commit(|core| ((), core.reset()));
    }

    /// Resets a single static field back to its initial value.
    pub fn reset_field<V: Clone + 'static>(&self, path: &FieldPath<M, V>)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.reset_field(path)));
    }

    /// Replaces both current and initial values with `new_initial`.
    pub fn reinitialize(&self, new_initial: M)
    where
        M: Clone,
    {
        if let Ok(rt) = self.runtime.try_read()
            && rt.is_active()
        {
            rt.submit_generation
                .set(rt.submit_generation.get().saturating_add(1));
        }
        let _ = self.commit(|core| ((), core.reinitialize(new_initial)));
    }

    /// Runs mount-time (`ValidationTrigger::MOUNT`) sync and async validators.
    pub fn validate_initialization(&self)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.validate_initialization()));
    }

    /// Explicitly validates a single field for `event`.
    pub fn validate_field(&self, id: &FieldIdentity, event: ValidationEvent)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.validate_field(id, event)));
    }

    /// Explicitly validates all registered sync and async validators for `event`.
    pub fn validate_all(&self, event: ValidationEvent)
    where
        M: Clone,
    {
        let _ = self.commit(|core| ((), core.validate_all(event)));
    }

    /// Updates the active [`ValidationLogic`].
    pub fn set_validation_logic(&self, logic: ValidationLogic) {
        if let Ok(rt) = self.runtime.try_read()
            && rt.is_active()
        {
            rt.core.borrow_mut().set_validation_logic(logic);
        }
    }

    /// Installs an [`ExternalPathSchema`] used to route server/submit external path errors.
    pub fn set_external_path_schema(&self, schema: ExternalPathSchema) {
        if let Ok(rt) = self.runtime.try_read()
            && rt.is_active()
        {
            *rt.external_path_schema.borrow_mut() = schema;
        }
    }

    /// Registers a synchronous field validator targeting `path`.
    pub fn register_sync_field_validator<V, F>(
        &self,
        path: FieldPath<M, V>,
        triggers: ValidationTrigger,
        validator: F,
    ) -> Option<ValidatorId>
    where
        V: 'static,
        F: Fn(&V, &M) -> Vec<E> + 'static,
    {
        let rt = self.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        Some(
            rt.core
                .borrow_mut()
                .register_sync_field_validator(path, triggers, validator),
        )
    }

    /// Registers a synchronous form-level validator.
    pub fn register_sync_form_validator<F>(
        &self,
        triggers: ValidationTrigger,
        validator: F,
    ) -> Option<ValidatorId>
    where
        F: Fn(&formcore::FormValidatorContext<'_, M>) -> Vec<(ValidationTarget, E)> + 'static,
    {
        let rt = self.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        Some(
            rt.core
                .borrow_mut()
                .register_sync_form_validator(triggers, validator),
        )
    }

    /// Registers an asynchronous field validator with debounce and sync-short-circuit semantics.
    pub fn register_async_field_validator<F, Fut>(
        &self,
        target: FieldIdentity,
        triggers: ValidationTrigger,
        debounce_ms: u32,
        async_always: bool,
        validator: F,
    ) -> Option<ValidatorId>
    where
        F: Fn(M, AsyncValidationStart) -> Fut + 'static,
        Fut: Future<Output = Vec<E>> + 'static,
    {
        let rt = self.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let target_clone = target.clone();
        let id = rt.core.borrow_mut().register_async_field_validator(
            target,
            triggers,
            debounce_ms,
            async_always,
        );
        let validator = Rc::new(validator);
        rt.async_validators.borrow_mut().insert(
            id,
            Rc::new(move |model, start| {
                let target_inner = target_clone.clone();
                let fut = (validator)(model, start);
                Box::pin(async move {
                    let errs = fut.await;
                    errs.into_iter()
                        .map(|e| (ValidationTarget::Field(target_inner.clone()), e))
                        .collect()
                })
            }),
        );
        Some(id)
    }

    /// Registers an asynchronous form-level validator producing targeted diagnostics.
    pub fn register_async_form_validator<F, Fut>(
        &self,
        triggers: ValidationTrigger,
        debounce_ms: u32,
        async_always: bool,
        validator: F,
    ) -> Option<ValidatorId>
    where
        F: Fn(M, AsyncValidationStart) -> Fut + 'static,
        Fut: Future<Output = Vec<(ValidationTarget, E)>> + 'static,
    {
        let rt = self.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let id = rt
            .core
            .borrow_mut()
            .register_async_form_validator(triggers, debounce_ms, async_always);
        let validator = Rc::new(validator);
        rt.async_validators.borrow_mut().insert(
            id,
            Rc::new(move |model, start| Box::pin((validator)(model, start))),
        );
        Some(id)
    }

    /// Unregisters a sync or async validator, cancelling active runs and clearing its errors.
    pub fn unregister_validator(&self, id: ValidatorId)
    where
        M: Clone,
    {
        if let Ok(rt) = self.runtime.try_read() {
            rt.async_validators.borrow_mut().remove(&id);
        }
        let _ = self.commit(|core| ((), core.unregister_validator(id)));
    }

    /// Registers a linked-field change dependency: changing `listen_to` revalidates `dependent`.
    pub fn on_change_listen_to(&self, dependent: FieldIdentity, listen_to: FieldIdentity) {
        if let Ok(rt) = self.runtime.try_read()
            && rt.is_active()
        {
            rt.core
                .borrow_mut()
                .on_change_listen_to(dependent, listen_to);
        }
    }

    /// Registers a linked-field blur dependency: blurring `listen_to` revalidates `dependent`.
    pub fn on_blur_listen_to(&self, dependent: FieldIdentity, listen_to: FieldIdentity) {
        if let Ok(rt) = self.runtime.try_read()
            && rt.is_active()
        {
            rt.core
                .borrow_mut()
                .on_blur_listen_to(dependent, listen_to);
        }
    }

    /// Registers a sibling-relative change link inside collection items.
    pub fn on_change_listen_to_sibling(
        &self,
        scope_prefix: Option<FieldIdentity>,
        dependent_rel: FieldIdentity,
        listen_to_rel: FieldIdentity,
    ) {
        if let Ok(rt) = self.runtime.try_read()
            && rt.is_active()
        {
            rt.core.borrow_mut().on_change_listen_to_sibling(
                scope_prefix,
                dependent_rel,
                listen_to_rel,
            );
        }
    }

    /// Registers a sibling-relative blur link inside collection items.
    pub fn on_blur_listen_to_sibling(
        &self,
        scope_prefix: Option<FieldIdentity>,
        dependent_rel: FieldIdentity,
        listen_to_rel: FieldIdentity,
    ) {
        if let Ok(rt) = self.runtime.try_read()
            && rt.is_active()
        {
            rt.core.borrow_mut().on_blur_listen_to_sibling(
                scope_prefix,
                dependent_rel,
                listen_to_rel,
            );
        }
    }

    /// Registers a listener invoked during Phase 4 whenever `target`'s value or draft changes.
    pub fn register_field_listener(
        &self,
        target: FieldIdentity,
        callback: impl FnMut() + 'static,
    ) -> Option<ListenerId> {
        let rt = self.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        Some(rt.add_listener(target, callback))
    }

    /// Unregisters a listener previously registered with [`Self::register_field_listener`].
    pub fn unregister_field_listener(&self, id: ListenerId) {
        if let Ok(rt) = self.runtime.try_read() {
            rt.remove_listener(id);
        }
    }

    /// Low-level submission trigger returning the raw [`SubmitTransition`] decision.
    pub fn request_submit_with_intent<Intent>(
        &self,
        intent: Intent,
    ) -> Option<Result<SubmitTransition<M, Intent>, SubmitBlocker>>
    where
        M: Clone,
    {
        self.commit(|core| match core.request_submit_with_intent(intent) {
            Ok(transition) => {
                let effects = transition.effects.clone();
                (Ok(transition), effects)
            }
            Err(blocker) => (Err(blocker), FormEffects::new()),
        })
    }

    /// Low-level completion of an active submission started via [`Self::request_submit_with_intent`].
    pub fn finish_submission(&self, id: SubmissionId, outcome: SubmissionOutcome<E>)
    where
        M: Clone,
    {
        let schema = self
            .runtime
            .try_read()
            .ok()
            .map(|rt| rt.external_path_schema.borrow().clone())
            .unwrap_or_default();
        let _ = self.commit(|core| {
            (
                (),
                core.finish_submission_with_schema(id, outcome, &schema),
            )
        });
    }

    // -------------------------------------------------------------------------
    // Form-Level Reactive Selectors
    // -------------------------------------------------------------------------

    /// Returns non-sticky form dirty state (`has_parse_blockers || values != initial_values`).
    pub fn is_dirty(&self) -> bool
    where
        M: PartialEq,
    {
        self.read_form_meta(|core| core.is_dirty()).unwrap_or(false)
    }

    /// Returns `true` if any field was touched or a submission was attempted.
    pub fn is_touched(&self) -> bool {
        self.read_form_meta(|core| core.is_touched())
            .unwrap_or(false)
    }

    /// Returns `true` while a submission is actively in flight.
    pub fn is_submitting(&self) -> bool {
        self.read_form_meta(|core| core.is_submitting())
            .unwrap_or(false)
    }

    /// Returns `true` while any async validator is actively running.
    pub fn is_validating(&self) -> bool {
        self.read_form_meta(|core| core.is_validating())
            .unwrap_or(false)
    }

    /// Returns `true` when the form is not submitting, has no parse blockers, has no errors,
    /// and has no pending async validations.
    pub fn can_submit(&self) -> bool {
        self.read_form_meta(|core| core.can_submit())
            .unwrap_or(false)
    }

    /// Returns the number of submission attempts since initialization or last `reset()`.
    pub fn submission_attempts(&self) -> u64 {
        self.read_form_meta(|core| core.submission_attempts())
            .unwrap_or(0)
    }

    /// Returns the number of accepted submissions since initialization or last `reset()`.
    pub fn successful_submissions(&self) -> u64 {
        self.read_form_meta(|core| core.successful_submissions())
            .unwrap_or(0)
    }

    /// Returns the current monotonic form version counter.
    pub fn form_version(&self) -> u64 {
        self.read_form_meta(|core| core.form_version()).unwrap_or(0)
    }

    /// Returns `true` if any field holds an active parse blocker.
    pub fn has_parse_blockers(&self) -> bool {
        self.read_form_meta(|core| core.has_parse_blockers())
            .unwrap_or(false)
    }

    /// Returns all form-level errors, subscribing to form error updates.
    pub fn form_errors(&self) -> Vec<E>
    where
        E: Clone,
    {
        let Ok(rt) = self.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        rt.reactivity.borrow().subscribe_form_errors();
        rt.core
            .borrow()
            .form_errors()
            .into_iter()
            .cloned()
            .collect()
    }

    /// Returns all visible errors across the entire form in deterministic order.
    pub fn visible_errors(&self) -> Vec<FormError<E>>
    where
        E: Clone,
    {
        let Ok(rt) = self.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        rt.reactivity.borrow().subscribe_form_errors();
        rt.reactivity.borrow().subscribe_form_meta();
        rt.core
            .borrow()
            .visible_errors()
            .into_iter()
            .map(|e| FormError {
                target: e.target,
                source: e.source,
                error: e.error.clone(),
            })
            .collect()
    }

    fn read_form_meta<R>(&self, f: impl FnOnce(&FormCore<M, E>) -> R) -> Option<R> {
        let rt = self.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        rt.reactivity.borrow().subscribe_form_meta();
        Some(f(&rt.core.borrow()))
    }
}

// =============================================================================
// FieldHandle<M, V, E>
// =============================================================================

/// `Copy + Clone + PartialEq` handle to a static typed field backed by a deduplicated
/// owner-scoped [`FieldSlot<M, V>`].
///
/// Implements [`Readable`] (`Target = V`, `Storage = UnsyncStorage`) and cached
/// `From<FieldHandle<M, V, E>> for ReadSignal<V>` (powering `SuperInto<ReadSignal<V>>` with
/// stable `PartialEq` across renders and zero `Owner` slot growth).
pub struct FieldHandle<M, V: 'static, E = String> {
    form: FormHandle<M, E>,
    slot: Option<CopyValue<FieldSlot<M, V>>>,
}

impl<M, V: 'static, E> Copy for FieldHandle<M, V, E> {}

impl<M, V: 'static, E> Clone for FieldHandle<M, V, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, V: 'static, E> PartialEq for FieldHandle<M, V, E> {
    fn eq(&self, other: &Self) -> bool {
        self.form == other.form && self.slot == other.slot
    }
}

impl<M, V: 'static, E> Eq for FieldHandle<M, V, E> {}

impl<M, V: 'static, E> fmt::Debug for FieldHandle<M, V, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldHandle")
            .field("form", &self.form)
            .finish()
    }
}

impl<M: 'static, V: 'static, E: 'static> Readable for FieldHandle<M, V, E> {
    type Target = V;
    type Storage = UnsyncStorage;

    #[track_caller]
    fn try_read_unchecked(&self) -> Result<ReadableRef<'static, Self>, BorrowError> {
        let slot_cv = self.slot.ok_or_else(dropped_borrow_error)?;
        let (cached_value, subscribers) = {
            let slot = slot_cv.try_peek_unchecked()?;
            (slot.cached_value, slot.subscribers.clone())
        };
        if let Some(ctx) = ReactiveContext::current() {
            ctx.subscribe(subscribers);
        }
        cached_value.try_peek_unchecked()
    }

    #[track_caller]
    fn try_peek_unchecked(&self) -> Result<ReadableRef<'static, Self>, BorrowError> {
        let slot_cv = self.slot.ok_or_else(dropped_borrow_error)?;
        let cached_value = slot_cv.try_peek_unchecked()?.cached_value;
        cached_value.try_peek_unchecked()
    }

    fn subscribers(&self) -> Subscribers {
        let Some(slot_cv) = self.slot else {
            return Subscribers::new_noop();
        };
        slot_cv
            .try_peek_unchecked()
            .map(|slot| slot.subscribers.clone())
            .unwrap_or_else(|_| Subscribers::new_noop())
    }
}

impl<M: 'static, V: 'static, E: 'static> From<FieldHandle<M, V, E>> for ReadSignal<V> {
    fn from(field: FieldHandle<M, V, E>) -> Self {
        field.read_signal()
    }
}

impl<M: 'static, V: 'static, E: 'static> FieldHandle<M, V, E> {
    /// Returns the owning [`FormHandle`].
    pub fn form(&self) -> FormHandle<M, E> {
        self.form
    }

    /// Returns the field's [`FieldIdentity`] (or [`FieldIdentity::root`] if unmounted).
    pub fn identity(&self) -> FieldIdentity {
        self.try_identity().unwrap_or_else(FieldIdentity::root)
    }

    /// Fallibly returns the field's [`FieldIdentity`].
    pub fn try_identity(&self) -> Option<FieldIdentity> {
        let slot = self.slot?.try_peek_unchecked().ok()?;
        Some(slot.path.identity().clone())
    }

    /// Returns the rendered field name (or empty string if unmounted).
    pub fn name(&self) -> String {
        let Some(slot_cv) = self.slot else {
            return String::new();
        };
        slot_cv
            .try_peek_unchecked()
            .map(|slot| slot.path.field_name().to_owned())
            .unwrap_or_default()
    }

    /// Returns a clone of the underlying [`FieldPath<M, V>`], if alive.
    pub fn path(&self) -> Option<FieldPath<M, V>> {
        let slot = self.slot?.try_peek_unchecked().ok()?;
        Some(slot.path.clone())
    }

    /// Returns a cached [`ReadSignal<V>`] allocated once under the owning scope's [`Owner`].
    ///
    /// Repeated calls across renders return `PartialEq`-equal handles with zero `Owner` growth.
    pub fn read_signal(&self) -> ReadSignal<V> {
        let slot_cv = self
            .slot
            .expect("FieldHandle::read_signal called on unmounted form");
        let slot = slot_cv
            .try_peek_unchecked()
            .expect("FieldHandle::read_signal called after form unmounted");
        *slot.cached_read_signal.get_or_init(|| {
            let field = *self;
            if let Ok(rt) = self.form.runtime.try_read() {
                rt.in_owner_scope(|| ReadSignal::new(field))
            } else {
                ReadSignal::new(field)
            }
        })
    }

    /// Reads the current typed field value and subscribes to [`FieldDirtyFlags::VALUE`].
    pub fn value(&self) -> V
    where
        V: Clone,
    {
        self.try_value()
            .expect("FieldHandle::value called after owning form component unmounted")
    }

    /// Fallibly reads the current typed field value and subscribes to [`FieldDirtyFlags::VALUE`].
    ///
    /// Returns `None` cleanly if the owning component has already unmounted.
    pub fn try_value(&self) -> Option<V>
    where
        V: Clone,
    {
        let rt = self.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let path = self.path()?;
        rt.reactivity
            .borrow_mut()
            .subscribe_field(path.identity(), FieldDirtyFlags::VALUE);
        Some(rt.core.borrow().field_value(&path).clone())
    }

    /// Peeks at the current typed field value without subscribing.
    pub fn peek_value(&self) -> Option<V>
    where
        V: Clone,
    {
        let rt = self.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let path = self.path()?;
        Some(rt.core.borrow().field_value(&path).clone())
    }

    /// Updates this field's typed value through the 4-phase borrow-drop commit pipeline.
    ///
    /// Clean no-op if the owning component has already unmounted.
    pub fn set_value(&self, value: V)
    where
        M: Clone,
    {
        let Some(path) = self.path() else {
            return;
        };
        self.form.set_value(&path, value);
    }

    /// Mutates this field's typed value in place.
    pub fn update_value(&self, update: impl FnOnce(&mut V))
    where
        M: Clone,
    {
        let Some(path) = self.path() else {
            return;
        };
        self.form.update_value(&path, update);
    }

    /// Returns the active raw text draft if present, otherwise `value.to_string()`.
    ///
    /// Subscribes to `VALUE | DRAFT`. Returns an empty string cleanly if unmounted.
    pub fn draft_or_display(&self) -> String
    where
        V: fmt::Display,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return String::new();
        };
        if !rt.is_active() {
            return String::new();
        }
        let Some(path) = self.path() else {
            return String::new();
        };
        rt.reactivity.borrow_mut().subscribe_field(
            path.identity(),
            FieldDirtyFlags::VALUE | FieldDirtyFlags::DRAFT,
        );
        let core = rt.core.borrow();
        if let Some(raw) = core.raw_draft_text(path.identity()) {
            raw.to_owned()
        } else {
            core.field_value(&path).to_string()
        }
    }

    /// Applies raw text input through `parser` with parse-blocker isolation.
    pub fn set_from_str(
        &self,
        raw: impl Into<String>,
        parser: impl FnOnce(&str) -> Result<V, E>,
    ) where
        M: Clone,
        E: Clone,
    {
        let Some(path) = self.path() else {
            return;
        };
        self.form.set_from_str(&path, raw, parser);
    }

    /// Convenience wrapper over [`Self::set_from_str`] using [`FromStr`].
    pub fn set_from_str_parse(&self, raw: impl Into<String>)
    where
        M: Clone,
        E: Clone,
        V: FromStr,
        <V as FromStr>::Err: Into<E>,
    {
        self.set_from_str(raw, |s| s.parse::<V>().map_err(Into::into));
    }

    /// Clears any clean (non-parse-blocked) raw draft for blur-time display normalization.
    pub fn clear_clean_raw_draft(&self)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        let _ = self
            .form
            .commit(|core| ((), core.clear_clean_raw_draft(&id)));
    }

    /// Handles a blur event on this field.
    pub fn blur(&self)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        self.form.blur(&id);
    }

    /// Marks this field as touched without modifying its value.
    pub fn touch(&self)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        self.form.touch(&id);
    }

    /// Resets this field back to its initial value.
    pub fn reset(&self)
    where
        M: Clone,
        V: Clone,
    {
        let Some(path) = self.path() else {
            return;
        };
        self.form.reset_field(&path);
    }

    /// Imperatively attaches an [`ErrorSource::Manual`] error to this field.
    pub fn set_error(&self, error: E)
    where
        M: Clone,
    {
        self.set_error_with_source(ErrorSource::Manual, error);
    }

    /// Imperatively attaches an error with an explicit [`ErrorSource`] to this field.
    pub fn set_error_with_source(&self, source: ErrorSource, error: E)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        self.form
            .set_error(ValidationTarget::Field(id), source, error);
    }

    /// Clears errors on this field matching `source` (or all sources when `None`).
    pub fn clear_error(&self, source: Option<ErrorSource>)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        self.form
            .clear_error(&ValidationTarget::Field(id), source);
    }

    /// Returns all errors attached to this field, subscribing strictly to [`FieldDirtyFlags::ERRORS`].
    pub fn errors(&self) -> Vec<E>
    where
        E: Clone,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        let Some(id) = self.try_identity() else {
            return Vec::new();
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        rt.core
            .borrow()
            .field_errors(&id)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Returns all visible errors attached to this field, subscribing to [`FieldDirtyFlags::ERRORS`].
    pub fn visible_errors(&self) -> Vec<E>
    where
        E: Clone,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        let Some(id) = self.try_identity() else {
            return Vec::new();
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        rt.core
            .borrow()
            .visible_field_errors(&id)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Returns the first visible error on this field, if any.
    pub fn first_visible_error(&self) -> Option<E>
    where
        E: Clone,
    {
        self.visible_errors().into_iter().next()
    }

    /// Returns `true` when this field currently has at least one visible error.
    pub fn is_invalid_visible(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        !rt.core.borrow().visible_field_errors(&id).is_empty()
    }

    /// Returns non-sticky per-field dirty state (`has_parse_blocker || current != initial`).
    pub fn is_dirty(&self) -> bool
    where
        V: PartialEq,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(path) = self.path() else {
            return false;
        };
        rt.reactivity.borrow_mut().subscribe_field(
            path.identity(),
            FieldDirtyFlags::VALUE | FieldDirtyFlags::DRAFT | FieldDirtyFlags::META,
        );
        rt.core.borrow().is_field_dirty(&path)
    }

    /// Returns `true` if this field has been touched (or submission has been attempted).
    pub fn is_touched(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::META);
        rt.core.borrow().is_field_touched(&id)
    }

    /// Returns `true` if this field has been blurred.
    pub fn is_blurred(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::META);
        rt.core.borrow().is_blurred(&id)
    }

    /// Returns `true` while any async validator targeting this field is actively running.
    pub fn is_validating(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::META);
        rt.core.borrow().is_field_validating(&id)
    }

    /// Returns `true` if this field currently holds a raw draft parse blocker.
    pub fn has_parse_blocker(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::DRAFT);
        rt.core.borrow().has_parse_blocker(&id)
    }

    /// Returns the stored raw text draft for this field, if any.
    pub fn raw_draft_text(&self) -> Option<String> {
        let rt = self.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let id = self.try_identity()?;
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::DRAFT);
        rt.core.borrow().raw_draft_text(&id).map(str::to_owned)
    }

    /// Registers a listener for changes to this field and returns its [`ListenerId`].
    pub fn register_listener(&self, callback: impl FnMut() + 'static) -> Option<ListenerId> {
        let id = self.try_identity()?;
        self.form.register_field_listener(id, callback)
    }
}

// =============================================================================
// CollectionHandle<M, I, E> & CollectionItemHandle<M, I, E>
// =============================================================================

/// `Copy + Clone + PartialEq` handle to a dynamic top-level or nested `Vec<I>` collection.
pub struct CollectionHandle<M, I, E = String> {
    form: FormHandle<M, E>,
    slot: Option<CopyValue<CollectionSlot<M, I>>>,
}

impl<M, I, E> Copy for CollectionHandle<M, I, E> {}

impl<M, I, E> Clone for CollectionHandle<M, I, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, I, E> PartialEq for CollectionHandle<M, I, E> {
    fn eq(&self, other: &Self) -> bool {
        self.form == other.form && self.slot == other.slot
    }
}

impl<M, I, E> Eq for CollectionHandle<M, I, E> {}

impl<M, I, E> fmt::Debug for CollectionHandle<M, I, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectionHandle")
            .field("form", &self.form)
            .finish()
    }
}

impl<M: 'static, I: 'static, E: 'static> CollectionHandle<M, I, E> {
    /// Returns the owning [`FormHandle`].
    pub fn form(&self) -> FormHandle<M, E> {
        self.form
    }

    /// Returns this collection container's [`FieldIdentity`].
    pub fn identity(&self) -> FieldIdentity {
        self.try_identity().unwrap_or_else(FieldIdentity::root)
    }

    /// Fallibly returns this collection container's [`FieldIdentity`].
    pub fn try_identity(&self) -> Option<FieldIdentity> {
        let slot = self.slot?.try_peek_unchecked().ok()?;
        Some(slot.path.collection_identity().clone())
    }

    pub(crate) fn path(&self) -> Option<CollectionPathKind<M, I>> {
        let slot = self.slot?.try_peek_unchecked().ok()?;
        Some(slot.path.clone())
    }

    /// Returns ordered [`CollectionItemHandle`]s for every live item, subscribing strictly to
    /// `FieldDirtyFlags::STRUCTURE` on this collection.
    pub fn items(&self) -> Vec<CollectionItemHandle<M, I, E>> {
        self.item_ids()
            .into_iter()
            .map(|item_id| CollectionItemHandle {
                collection: *self,
                item_id,
            })
            .collect()
    }

    /// Returns ordered stable [`CollectionItemId`]s for every live item, subscribing to
    /// `FieldDirtyFlags::STRUCTURE`.
    pub fn item_ids(&self) -> Vec<CollectionItemId> {
        let Ok(rt) = self.form.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        let Some(path) = self.path() else {
            return Vec::new();
        };
        let col_id = path.collection_identity().clone();
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&col_id, FieldDirtyFlags::STRUCTURE);

        // Fast path if already tracked; otherwise lazily track with a short mutable borrow.
        if let Some(existing) = rt.core.borrow().collection_ids(&path) {
            return existing.to_vec();
        }
        rt.core
            .borrow_mut()
            .track_collection(&path)
            .unwrap_or_default()
    }

    /// Returns the live item count, subscribing to `FieldDirtyFlags::STRUCTURE`.
    pub fn len(&self) -> usize {
        let Ok(rt) = self.form.runtime.try_read() else {
            return 0;
        };
        if !rt.is_active() {
            return 0;
        }
        let Some(path) = self.path() else {
            return 0;
        };
        let col_id = path.collection_identity().clone();
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&col_id, FieldDirtyFlags::STRUCTURE);
        rt.core.borrow().collection_len(&path).unwrap_or(0)
    }

    /// Returns `true` when the collection has zero items.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends `item` to the end of this collection and returns its stable [`CollectionItemId`].
    pub fn append(&self, item: I) -> Option<CollectionItemId>
    where
        M: Clone,
    {
        let path = self.path()?;
        self.form
            .commit(|core| match core.collection_append(&path, item) {
                Some((id, effects)) => (Some(id), effects),
                None => (None, FormEffects::new()),
            })
            .flatten()
    }

    /// Alias for [`Self::append`].
    pub fn push(&self, item: I) -> Option<CollectionItemId>
    where
        M: Clone,
    {
        self.append(item)
    }

    /// Inserts `item` at `index` (clamped to `len`) and returns its stable [`CollectionItemId`].
    pub fn insert(&self, index: usize, item: I) -> Option<CollectionItemId>
    where
        M: Clone,
    {
        let path = self.path()?;
        self.form
            .commit(|core| match core.collection_insert(&path, index, item) {
                Some((id, effects)) => (Some(id), effects),
                None => (None, FormEffects::new()),
            })
            .flatten()
    }

    /// Removes `item_id`, pruning its nested subtree drafts/errors/meta/async validators.
    pub fn remove(&self, item_id: CollectionItemId) -> Option<I>
    where
        M: Clone,
    {
        let path = self.path()?;
        self.form
            .commit(|core| match core.collection_remove(&path, item_id) {
                Some((removed, effects)) => (Some(removed), effects),
                None => (None, FormEffects::new()),
            })
            .flatten()
    }

    /// Moves `item_id` to `new_index`, preserving all surviving item drafts and nested state.
    pub fn move_to_index(&self, item_id: CollectionItemId, new_index: usize) -> bool
    where
        M: Clone,
    {
        let Some(path) = self.path() else {
            return false;
        };
        self.form
            .commit(|core| match core.collection_move_to_index(&path, item_id, new_index) {
                Some(effects) => (true, effects),
                None => (false, FormEffects::new()),
            })
            .unwrap_or(false)
    }

    /// Swaps two live items by their stable [`CollectionItemId`]s.
    pub fn swap(&self, a: CollectionItemId, b: CollectionItemId) -> bool
    where
        M: Clone,
    {
        let Some(path) = self.path() else {
            return false;
        };
        self.form
            .commit(|core| match core.collection_swap(&path, a, b) {
                Some(effects) => (true, effects),
                None => (false, FormEffects::new()),
            })
            .unwrap_or(false)
    }

    /// Replaces all items in this collection, retiring previous IDs and returning fresh IDs.
    pub fn replace(&self, items: Vec<I>) -> Option<Vec<CollectionItemId>>
    where
        M: Clone,
    {
        let path = self.path()?;
        self.form
            .commit(|core| match core.collection_replace(&path, items) {
                Some((ids, effects)) => (Some(ids), effects),
                None => (None, FormEffects::new()),
            })
            .flatten()
    }

    /// Removes all items from this collection.
    pub fn clear(&self) -> bool
    where
        M: Clone,
    {
        let Some(path) = self.path() else {
            return false;
        };
        self.form
            .commit(|core| match core.collection_clear(&path) {
                Some(effects) => (true, effects),
                None => (false, FormEffects::new()),
            })
            .unwrap_or(false)
    }

    /// Returns all errors attached directly to this collection container.
    pub fn errors(&self) -> Vec<E>
    where
        E: Clone,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        let Some(id) = self.try_identity() else {
            return Vec::new();
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        rt.core
            .borrow()
            .field_errors(&id)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Returns visible errors attached directly to this collection container.
    pub fn visible_errors(&self) -> Vec<E>
    where
        E: Clone,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        let Some(id) = self.try_identity() else {
            return Vec::new();
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        rt.core
            .borrow()
            .visible_field_errors(&id)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Returns the first visible error on this collection container.
    pub fn first_visible_error(&self) -> Option<E>
    where
        E: Clone,
    {
        self.visible_errors().into_iter().next()
    }

    /// Returns `true` if this collection container has any visible errors.
    pub fn is_invalid_visible(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        !rt.core.borrow().visible_field_errors(&id).is_empty()
    }
}

/// `Copy + Clone + PartialEq` handle to one live collection item keyed by [`CollectionItemId`].
///
/// [`Self::index`], [`Self::is_first`], and [`Self::is_last`] subscribe to the enclosing
/// collection's `CollectionStructure` (`FieldDirtyFlags::STRUCTURE`) so surviving rows re-render
/// on sibling removal or reordering even when component props compare `PartialEq == true`.
pub struct CollectionItemHandle<M, I, E = String> {
    collection: CollectionHandle<M, I, E>,
    item_id: CollectionItemId,
}

impl<M, I, E> Copy for CollectionItemHandle<M, I, E> {}

impl<M, I, E> Clone for CollectionItemHandle<M, I, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, I, E> PartialEq for CollectionItemHandle<M, I, E> {
    fn eq(&self, other: &Self) -> bool {
        self.collection == other.collection && self.item_id == other.item_id
    }
}

impl<M, I, E> Eq for CollectionItemHandle<M, I, E> {}

impl<M, I, E> fmt::Debug for CollectionItemHandle<M, I, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectionItemHandle")
            .field("item_id", &self.item_id)
            .finish()
    }
}

impl<M: 'static, I: 'static, E: 'static> CollectionItemHandle<M, I, E> {
    /// Returns this item's stable [`CollectionItemId`].
    pub fn id(&self) -> CollectionItemId {
        self.item_id
    }

    /// Returns this item's hierarchical [`FieldIdentity`] (`col[#id]`).
    pub fn identity(&self) -> FieldIdentity {
        self.collection.identity().join_item(self.item_id)
    }

    /// Returns the parent [`CollectionHandle`].
    pub fn collection(&self) -> CollectionHandle<M, I, E> {
        self.collection
    }

    /// Returns the owning [`FormHandle`].
    pub fn form(&self) -> FormHandle<M, E> {
        self.collection.form()
    }

    /// Returns the fallible [`ItemPath<M, I>`] addressing this item.
    pub fn item_path(&self) -> Option<ItemPath<M, I>> {
        Some(self.collection.path()?.item_path(self.item_id))
    }

    /// Returns this item's current zero-based index, subscribing to `CollectionStructure`.
    pub fn index(&self) -> Option<usize> {
        let rt = self.collection.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let path = self.collection.path()?;
        let col_id = path.collection_identity().clone();
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&col_id, FieldDirtyFlags::STRUCTURE);
        if rt.core.borrow().collection_ids(&path).is_none() {
            let _ = rt.core.borrow_mut().track_collection(&path);
        }
        rt.core.borrow().collection_index_of(&path, self.item_id)
    }

    /// Returns `true` when this item is currently at index `0`, subscribing to `CollectionStructure`.
    pub fn is_first(&self) -> bool {
        self.index() == Some(0)
    }

    /// Returns `true` when this item is currently the last item in its collection, subscribing to
    /// `CollectionStructure`.
    pub fn is_last(&self) -> bool {
        let len = self.collection.len();
        len > 0 && self.index().is_some_and(|idx| idx + 1 == len)
    }

    /// Returns a deduplicated, `Copy + Clone + PartialEq` [`ItemFieldHandle`] for a child field
    /// inside this item.
    pub fn field<V>(&self, child: FieldPath<I, V>) -> ItemFieldHandle<M, V, E>
    where
        V: 'static,
    {
        let slot = self.item_path().and_then(|item_path| {
            let field_path = item_path.join(child);
            self.collection
                .form
                .runtime
                .try_read()
                .ok()
                .and_then(|rt| rt.get_or_create_item_field_slot(field_path))
        });
        ItemFieldHandle {
            form: self.collection.form,
            slot,
        }
    }

    /// Returns a deduplicated [`CollectionHandle`] for a nested `Vec<Sub>` inside this item.
    pub fn nested_collection<Sub>(&self, child: FieldPath<I, Vec<Sub>>) -> CollectionHandle<M, Sub, E>
    where
        Sub: 'static,
    {
        let slot = self.item_path().and_then(|item_path| {
            let nested_path = item_path.join(child);
            self.collection
                .form
                .runtime
                .try_read()
                .ok()
                .and_then(|rt| {
                    rt.get_or_create_collection_slot(CollectionPathKind::Item(nested_path))
                })
        });
        CollectionHandle {
            form: self.collection.form,
            slot,
        }
    }

    /// Reads this item's full value, subscribing to `FieldDirtyFlags::VALUE` on this item.
    pub fn value(&self) -> Option<I>
    where
        I: Clone,
    {
        let rt = self.collection.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let item_path = self.item_path()?;
        rt.reactivity
            .borrow_mut()
            .subscribe_field(item_path.identity(), FieldDirtyFlags::VALUE);
        rt.core.borrow().item_value(&item_path).cloned()
    }

    /// Overwrites this item's full value.
    pub fn set_value(&self, value: I) -> bool
    where
        M: Clone,
    {
        let Some(item_path) = self.item_path() else {
            return false;
        };
        self.collection
            .form
            .commit(|core| match core.set_item_field(&item_path, value) {
                Some(effects) => (true, effects),
                None => (false, FormEffects::new()),
            })
            .unwrap_or(false)
    }

    /// Removes this item from its parent collection.
    pub fn remove(&self) -> Option<I>
    where
        M: Clone,
    {
        self.collection.remove(self.item_id)
    }

    /// Moves this item to `new_index` inside its parent collection.
    pub fn move_to_index(&self, new_index: usize) -> bool
    where
        M: Clone,
    {
        self.collection.move_to_index(self.item_id, new_index)
    }

    /// Moves this item one slot earlier if not already first.
    pub fn move_up(&self) -> bool
    where
        M: Clone,
    {
        let Some(idx) = self.index() else {
            return false;
        };
        if idx == 0 {
            return false;
        }
        self.move_to_index(idx - 1)
    }

    /// Moves this item one slot later if not already last.
    pub fn move_down(&self) -> bool
    where
        M: Clone,
    {
        let Some(idx) = self.index() else {
            return false;
        };
        self.move_to_index(idx + 1)
    }
}

// =============================================================================
// ItemFieldHandle<M, V, E>
// =============================================================================

/// `Copy + Clone + PartialEq` handle to a field nested inside one or more dynamic collection items.
///
/// Reads subscribe strictly to the item-field's own [`FieldIdentity`] (never to the parent
/// collection's `STRUCTURE`), keeping untouched row field components completely isolated when
/// sibling rows are appended or reordered.
pub struct ItemFieldHandle<M, V, E = String> {
    form: FormHandle<M, E>,
    slot: Option<CopyValue<ItemFieldSlot<M, V>>>,
}

impl<M, V, E> Copy for ItemFieldHandle<M, V, E> {}

impl<M, V, E> Clone for ItemFieldHandle<M, V, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, V, E> PartialEq for ItemFieldHandle<M, V, E> {
    fn eq(&self, other: &Self) -> bool {
        self.form == other.form && self.slot == other.slot
    }
}

impl<M, V, E> Eq for ItemFieldHandle<M, V, E> {}

impl<M, V, E> fmt::Debug for ItemFieldHandle<M, V, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ItemFieldHandle")
            .field("form", &self.form)
            .finish()
    }
}

impl<M: 'static, V: 'static, E: 'static> ItemFieldHandle<M, V, E> {
    /// Returns the owning [`FormHandle`].
    pub fn form(&self) -> FormHandle<M, E> {
        self.form
    }

    /// Returns this item field's hierarchical [`FieldIdentity`].
    pub fn identity(&self) -> FieldIdentity {
        self.try_identity().unwrap_or_else(FieldIdentity::root)
    }

    /// Fallibly returns this item field's [`FieldIdentity`].
    pub fn try_identity(&self) -> Option<FieldIdentity> {
        let slot = self.slot?.try_peek_unchecked().ok()?;
        Some(slot.path.identity().clone())
    }

    /// Returns a clone of the underlying [`ItemPath<M, V>`].
    pub fn path(&self) -> Option<ItemPath<M, V>> {
        let slot = self.slot?.try_peek_unchecked().ok()?;
        Some(slot.path.clone())
    }

    /// Computes the live index-rendered field name (e.g. `"items[0].title"`).
    pub fn live_name(&self) -> Option<String> {
        let rt = self.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let path = self.path()?;
        path.live_field_name(rt.core.borrow().collections())
    }

    /// Reads this item field's current value, subscribing strictly to `FieldDirtyFlags::VALUE`
    /// on this item field's identity (leaving untouched rows un-notified on collection append).
    pub fn value(&self) -> Option<V>
    where
        V: Clone,
    {
        let rt = self.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let path = self.path()?;
        rt.reactivity
            .borrow_mut()
            .subscribe_field(path.identity(), FieldDirtyFlags::VALUE);
        rt.core.borrow().item_value(&path).cloned()
    }

    /// Peeks at this item field's value without subscribing.
    pub fn peek_value(&self) -> Option<V>
    where
        V: Clone,
    {
        let rt = self.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let path = self.path()?;
        rt.core.borrow().item_value(&path).cloned()
    }

    /// Updates this item field's value, returning `false` cleanly if the enclosing item was removed.
    pub fn set_value(&self, value: V) -> bool
    where
        M: Clone,
    {
        let Some(path) = self.path() else {
            return false;
        };
        self.form
            .commit(|core| match core.set_item_field(&path, value) {
                Some(effects) => (true, effects),
                None => (false, FormEffects::new()),
            })
            .unwrap_or(false)
    }

    /// Mutates this item field's value in place.
    pub fn update_value(&self, update: impl FnOnce(&mut V)) -> bool
    where
        M: Clone,
    {
        let Some(path) = self.path() else {
            return false;
        };
        self.form
            .commit(|core| match core.update_item_field(&path, update) {
                Some(effects) => (true, effects),
                None => (false, FormEffects::new()),
            })
            .unwrap_or(false)
    }

    /// Returns the raw text draft if present, otherwise `value.to_string()`, or `""` if removed.
    pub fn draft_or_display(&self) -> String
    where
        V: fmt::Display,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return String::new();
        };
        if !rt.is_active() {
            return String::new();
        }
        let Some(path) = self.path() else {
            return String::new();
        };
        rt.reactivity.borrow_mut().subscribe_field(
            path.identity(),
            FieldDirtyFlags::VALUE | FieldDirtyFlags::DRAFT,
        );
        let core = rt.core.borrow();
        if let Some(raw) = core.raw_draft_text(path.identity()) {
            raw.to_owned()
        } else if let Some(val) = core.item_value(&path) {
            val.to_string()
        } else {
            String::new()
        }
    }

    /// Parses raw text input for this item field with parse-blocker isolation.
    pub fn set_from_str(
        &self,
        raw: impl Into<String>,
        parser: impl FnOnce(&str) -> Result<V, E>,
    ) -> bool
    where
        M: Clone,
        E: Clone,
    {
        let Some(path) = self.path() else {
            return false;
        };
        self.form
            .commit(|core| match core.set_item_raw_text(&path, raw, parser) {
                Some(effects) => (true, effects),
                None => (false, FormEffects::new()),
            })
            .unwrap_or(false)
    }

    /// Convenience wrapper over [`Self::set_from_str`] using [`FromStr`].
    pub fn set_from_str_parse(&self, raw: impl Into<String>) -> bool
    where
        M: Clone,
        E: Clone,
        V: FromStr,
        <V as FromStr>::Err: Into<E>,
    {
        self.set_from_str(raw, |s| s.parse::<V>().map_err(Into::into))
    }

    /// Clears any clean (non-parse-blocked) raw draft for blur-time display normalization.
    pub fn clear_clean_raw_draft(&self)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        let _ = self
            .form
            .commit(|core| ((), core.clear_clean_raw_draft(&id)));
    }

    /// Handles a blur event on this item field.
    pub fn blur(&self)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        self.form.blur(&id);
    }

    /// Marks this item field as touched.
    pub fn touch(&self)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        self.form.touch(&id);
    }

    /// Attaches an [`ErrorSource::Manual`] error to this item field.
    pub fn set_error(&self, error: E)
    where
        M: Clone,
    {
        self.set_error_with_source(ErrorSource::Manual, error);
    }

    /// Imperatively attaches an error with an explicit [`ErrorSource`] to this item field.
    pub fn set_error_with_source(&self, source: ErrorSource, error: E)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        self.form
            .set_error(ValidationTarget::Field(id), source, error);
    }

    /// Clears errors on this item field matching `source` (or all sources when `None`).
    pub fn clear_error(&self, source: Option<ErrorSource>)
    where
        M: Clone,
    {
        let Some(id) = self.try_identity() else {
            return;
        };
        self.form
            .clear_error(&ValidationTarget::Field(id), source);
    }

    /// Returns all errors on this item field, subscribing to `FieldDirtyFlags::ERRORS`.
    pub fn errors(&self) -> Vec<E>
    where
        E: Clone,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        let Some(id) = self.try_identity() else {
            return Vec::new();
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        rt.core
            .borrow()
            .field_errors(&id)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Returns visible errors on this item field, subscribing to `FieldDirtyFlags::ERRORS`.
    pub fn visible_errors(&self) -> Vec<E>
    where
        E: Clone,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return Vec::new();
        };
        if !rt.is_active() {
            return Vec::new();
        }
        let Some(id) = self.try_identity() else {
            return Vec::new();
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        rt.core
            .borrow()
            .visible_field_errors(&id)
            .into_iter()
            .cloned()
            .collect()
    }

    /// Returns the first visible error on this item field, if any.
    pub fn first_visible_error(&self) -> Option<E>
    where
        E: Clone,
    {
        self.visible_errors().into_iter().next()
    }

    /// Returns `true` when this item field has any visible error.
    pub fn is_invalid_visible(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::ERRORS);
        !rt.core.borrow().visible_field_errors(&id).is_empty()
    }

    /// Returns non-sticky dirty state for this item field.
    pub fn is_dirty(&self) -> bool
    where
        V: PartialEq,
    {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(path) = self.path() else {
            return false;
        };
        rt.reactivity.borrow_mut().subscribe_field(
            path.identity(),
            FieldDirtyFlags::VALUE | FieldDirtyFlags::DRAFT | FieldDirtyFlags::META,
        );
        rt.core.borrow().is_item_field_dirty(&path)
    }

    /// Returns `true` if this item field has been touched.
    pub fn is_touched(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::META);
        rt.core.borrow().is_field_touched(&id)
    }

    /// Returns `true` if this item field has been blurred.
    pub fn is_blurred(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::META);
        rt.core.borrow().is_blurred(&id)
    }

    /// Returns `true` while any async validator targeting this item field is running.
    pub fn is_validating(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::META);
        rt.core.borrow().is_field_validating(&id)
    }

    /// Returns `true` if this item field currently holds a raw draft parse blocker.
    pub fn has_parse_blocker(&self) -> bool {
        let Ok(rt) = self.form.runtime.try_read() else {
            return false;
        };
        if !rt.is_active() {
            return false;
        }
        let Some(id) = self.try_identity() else {
            return false;
        };
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::DRAFT);
        rt.core.borrow().has_parse_blocker(&id)
    }

    /// Returns the stored raw text draft for this item field, if any.
    pub fn raw_draft_text(&self) -> Option<String> {
        let rt = self.form.runtime.try_read().ok()?;
        if !rt.is_active() {
            return None;
        }
        let id = self.try_identity()?;
        rt.reactivity
            .borrow_mut()
            .subscribe_field(&id, FieldDirtyFlags::DRAFT);
        rt.core.borrow().raw_draft_text(&id).map(str::to_owned)
    }

    /// Registers a listener for changes to this item field and returns its [`ListenerId`].
    pub fn register_listener(&self, callback: impl FnMut() + 'static) -> Option<ListenerId> {
        let id = self.try_identity()?;
        self.form.register_field_listener(id, callback)
    }
}

fn dropped_borrow_error() -> BorrowError {
    let owner = Owner::<UnsyncStorage>::default();
    let dropped_box = owner.insert(());
    drop(owner);
    dropped_box.try_read().unwrap_err()
}
