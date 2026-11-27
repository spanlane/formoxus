//! Internal form runtime, namespace interning, deduplicated field/collection slots,
//! and strict 4-phase borrow-drop commit orchestration.

use std::any::{Any, TypeId};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll, Waker};

use dioxus::core::{Runtime, ScopeId, Subscribers, with_owner};
use dioxus::signals::{CopyValue, Owner, ReadSignal, ReadableExt, UnsyncStorage, WritableExt};
use formcore::{
    AsyncValidationStart, AsyncValidationToken, CollectionPath, CollectionRegistry, DirtySet,
    ExternalPathSchema, FieldDirtyFlags, FieldIdentity, FieldPath, FormCore, FormEffect,
    FormEffects, ItemPath, ValidationTarget, ValidatorId,
};

use crate::handles::FormHandle;
use crate::reactivity::{FormReactivity, has_strict_value_descendant};
use crate::tasks::{TaskHandleId, TaskSpawner};

static NEXT_NAMESPACE_ID: AtomicU32 = AtomicU32::new(1);

/// Maximum synchronous nested field-listener invocation depth before triggering an explicit
/// re-entrancy diagnostic panic.
pub const MAX_LISTENER_DEPTH: usize = 32;

/// Interned form instance namespace identifier.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct NamespaceId(pub u32);

impl NamespaceId {
    /// Allocates a fresh process-unique [`NamespaceId`].
    pub fn next() -> Self {
        let raw = NEXT_NAMESPACE_ID.fetch_add(1, Ordering::Relaxed);
        Self(raw)
    }

    /// Returns the raw numeric identifier.
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

/// Opaque identifier returned when registering a field listener.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ListenerId(pub u64);

impl ListenerId {
    /// Returns the raw numeric identifier.
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// Deduplicated field slot allocated under the owning component's [`Owner`].
///
/// Stores the typed [`FieldPath`], a synchronized [`CopyValue<V>`] for safe `Readable` reads
/// without holding a borrow on [`FormCore`], the shared value [`Subscribers`], and a lazily
/// cached [`ReadSignal<V>`] so repeated `SuperInto<ReadSignal<V>>` conversions never leak
/// generational box slots and preserve `PartialEq` across renders.
pub(crate) struct FieldSlot<M, V: 'static> {
    pub(crate) path: FieldPath<M, V>,
    pub(crate) cached_value: CopyValue<V>,
    pub(crate) cached_read_signal: OnceCell<ReadSignal<V>>,
    pub(crate) subscribers: Subscribers,
}

/// Unified collection path supporting both top-level [`FieldPath<M, Vec<I>>`] and arbitrarily
/// nested [`ItemPath<M, Vec<I>>`] collections.
pub(crate) enum CollectionPathKind<M, I> {
    Field(FieldPath<M, Vec<I>>),
    Item(ItemPath<M, Vec<I>>),
}

impl<M, I> Clone for CollectionPathKind<M, I> {
    fn clone(&self) -> Self {
        match self {
            Self::Field(p) => Self::Field(p.clone()),
            Self::Item(p) => Self::Item(p.clone()),
        }
    }
}

impl<M, I> PartialEq for CollectionPathKind<M, I> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Field(a), Self::Field(b)) => a == b,
            (Self::Item(a), Self::Item(b)) => a == b,
            _ => false,
        }
    }
}

impl<M, I> CollectionPath<M, I> for CollectionPathKind<M, I> {
    fn collection_identity(&self) -> &FieldIdentity {
        match self {
            Self::Field(p) => p.collection_identity(),
            Self::Item(p) => p.collection_identity(),
        }
    }

    fn resolve<'a>(&self, model: &'a M, collections: &CollectionRegistry) -> Option<&'a Vec<I>> {
        match self {
            Self::Field(p) => p.resolve(model, collections),
            Self::Item(p) => p.resolve(model, collections),
        }
    }

    fn resolve_mut<'a>(
        &self,
        model: &'a mut M,
        collections: &CollectionRegistry,
    ) -> Option<&'a mut Vec<I>> {
        match self {
            Self::Field(p) => p.resolve_mut(model, collections),
            Self::Item(p) => p.resolve_mut(model, collections),
        }
    }

    fn resolve_initial<'a>(
        &self,
        initial: &'a M,
        collections: &CollectionRegistry,
    ) -> Option<&'a Vec<I>> {
        match self {
            Self::Field(p) => p.resolve_initial(initial, collections),
            Self::Item(p) => p.resolve_initial(initial, collections),
        }
    }
}

impl<M, I> CollectionPathKind<M, I>
where
    M: 'static,
    I: 'static,
{
    pub(crate) fn item_path(&self, item_id: formcore::CollectionItemId) -> ItemPath<M, I> {
        match self {
            Self::Field(p) => p.item(item_id),
            Self::Item(p) => p.item(item_id),
        }
    }
}

/// Deduplicated collection slot allocated under the owning component's [`Owner`].
pub(crate) struct CollectionSlot<M, I> {
    pub(crate) path: CollectionPathKind<M, I>,
}

/// Deduplicated nested item-field slot allocated under the owning component's [`Owner`].
pub(crate) struct ItemFieldSlot<M, V> {
    pub(crate) path: ItemPath<M, V>,
}

struct FieldSlotEntry<M> {
    type_id: TypeId,
    identity: FieldIdentity,
    slot_any: Box<dyn Any>,
    path_eq: Box<dyn Fn(&dyn Any) -> bool>,
    sync_value: Box<dyn Fn(&M)>,
}

struct CollectionSlotEntry {
    type_id: TypeId,
    identity: FieldIdentity,
    slot_any: Box<dyn Any>,
    path_eq: Box<dyn Fn(&dyn Any) -> bool>,
}

struct ItemFieldSlotEntry {
    type_id: TypeId,
    identity: FieldIdentity,
    slot_any: Box<dyn Any>,
    path_eq: Box<dyn Fn(&dyn Any) -> bool>,
}

pub(crate) struct FieldListenerEntry {
    pub(crate) id: ListenerId,
    pub(crate) target: FieldIdentity,
    pub(crate) callback: Rc<RefCell<dyn FnMut() + 'static>>,
}

pub(crate) type AsyncValidatorRunner<M, E> = Rc<
    dyn Fn(M, AsyncValidationStart) -> Pin<Box<dyn Future<Output = Vec<(ValidationTarget, E)>> + 'static>>,
>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SubmitWaitOutcome {
    Ready,
    Blocked,
    Cancelled,
}

pub(crate) struct SubmitWaiterState {
    pub(crate) outcome: Option<SubmitWaitOutcome>,
    pub(crate) waker: Option<Waker>,
}

pub(crate) struct SubmitWaiterEntry {
    pub(crate) expected_version: u64,
    pub(crate) generation: u64,
    pub(crate) state: Rc<RefCell<SubmitWaiterState>>,
}

impl SubmitWaiterEntry {
    pub(crate) fn resolve(&self, outcome: SubmitWaitOutcome) {
        let waker = {
            let mut st = self.state.borrow_mut();
            if st.outcome.is_some() {
                return;
            }
            st.outcome = Some(outcome);
            st.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

pub(crate) struct SubmitWaitFuture {
    pub(crate) state: Rc<RefCell<SubmitWaiterState>>,
}

impl Future for SubmitWaitFuture {
    type Output = SubmitWaitOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut st = self.state.borrow_mut();
        if let Some(outcome) = st.outcome {
            Poll::Ready(outcome)
        } else {
            st.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Owner-scoped runtime backing a [`FormHandle`].
///
/// Held inside a single `CopyValue<FormRuntime<M, E>>` allocated in the owning component's scope.
/// Never mutated via `CopyValue::write()` after construction; every internal subsystem uses a
/// strictly scoped `RefCell` or `Cell` obeying the 4-phase borrow-drop commit discipline.
pub struct FormRuntime<M, E = String> {
    pub(crate) core: RefCell<FormCore<M, E>>,
    pub(crate) reactivity: RefCell<FormReactivity>,
    pub(crate) tasks: RefCell<Box<dyn TaskSpawner>>,
    pub(crate) runtime_weak: Option<Weak<Runtime>>,
    pub(crate) owner_scope: ScopeId,
    pub(crate) owner: Owner<UnsyncStorage>,
    pub(crate) active: Rc<Cell<bool>>,
    pub(crate) submit_generation: Cell<u64>,
    pub(crate) listener_depth: Cell<usize>,
    pub(crate) next_listener_id: Cell<u64>,
    pub(crate) listeners: RefCell<Vec<FieldListenerEntry>>,
    field_slots: RefCell<Vec<FieldSlotEntry<M>>>,
    collection_slots: RefCell<Vec<CollectionSlotEntry>>,
    item_field_slots: RefCell<Vec<ItemFieldSlotEntry>>,
    pub(crate) async_validators: RefCell<HashMap<ValidatorId, AsyncValidatorRunner<M, E>>>,
    pub(crate) active_async_tasks: RefCell<HashMap<AsyncValidationToken, TaskHandleId>>,
    pub(crate) submit_waiters: RefCell<Vec<SubmitWaiterEntry>>,
    pub(crate) external_path_schema: RefCell<ExternalPathSchema>,
}

impl<M, E> FormRuntime<M, E> {
    /// Creates a new [`FormRuntime`] bound to the currently active Dioxus scope and owner.
    pub(crate) fn new_in_current_scope<S: TaskSpawner>(
        core: FormCore<M, E>,
        spawner: S,
        active: Rc<Cell<bool>>,
    ) -> Self {
        let (runtime_weak, owner_scope, owner) = match Runtime::try_current() {
            Some(rt) => {
                let scope = rt.try_current_scope_id().unwrap_or(ScopeId::ROOT);
                let owner = dioxus::core::current_owner::<UnsyncStorage>();
                (Some(Rc::downgrade(&rt)), scope, owner)
            }
            None => (None, ScopeId::ROOT, Owner::<UnsyncStorage>::default()),
        };

        Self {
            core: RefCell::new(core),
            reactivity: RefCell::new(FormReactivity::new()),
            tasks: RefCell::new(Box::new(spawner)),
            runtime_weak,
            owner_scope,
            owner,
            active,
            submit_generation: Cell::new(0),
            listener_depth: Cell::new(0),
            next_listener_id: Cell::new(1),
            listeners: RefCell::new(Vec::new()),
            field_slots: RefCell::new(Vec::new()),
            collection_slots: RefCell::new(Vec::new()),
            item_field_slots: RefCell::new(Vec::new()),
            async_validators: RefCell::new(HashMap::new()),
            active_async_tasks: RefCell::new(HashMap::new()),
            submit_waiters: RefCell::new(Vec::new()),
            external_path_schema: RefCell::new(ExternalPathSchema::new()),
        }
    }

    /// Returns `true` while the owning component scope is still mounted.
    pub fn is_active(&self) -> bool {
        self.active.get()
    }

    /// Returns the owning [`ScopeId`].
    pub fn owner_scope(&self) -> ScopeId {
        self.owner_scope
    }

    /// Runs `f` with the owning scope's [`Owner<UnsyncStorage>`] (and runtime scope, if alive)
    /// active so newly allocated `CopyValue`s and cached `ReadSignal`s belong to the form owner.
    pub(crate) fn in_owner_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        if self.active.get()
            && let Some(rt) = self.runtime_weak.as_ref().and_then(Weak::upgrade)
        {
            rt.in_scope(self.owner_scope, || with_owner(self.owner.clone(), f))
        } else {
            with_owner(self.owner.clone(), f)
        }
    }

    /// Synchronizes materialized [`FieldSlot`] cached values for fields invalidated by `dirty`.
    ///
    /// Called strictly inside Phase 1 before dropping the `FormCore` borrow. Because
    /// `cached_value` is a `CopyValue<V>` (which carries `Subscribers::new_noop()`), writing here
    /// never triggers reactive notifications prematurely.
    pub(crate) fn sync_field_slots(&self, dirty: &DirtySet, model: &M) {
        let slots = self.field_slots.borrow();
        if slots.is_empty() {
            return;
        }
        if dirty.all_fields {
            for entry in slots.iter() {
                (entry.sync_value)(model);
            }
            return;
        }

        for entry in slots.iter() {
            let direct_dirty = dirty
                .flags_for(&entry.identity)
                .intersects(FieldDirtyFlags::VALUE);
            let ancestor_struct_dirty = !direct_dirty
                && dirty.fields.iter().any(|(dirty_id, flags)| {
                    flags.contains(FieldDirtyFlags::VALUE)
                        && dirty_id.contains(&entry.identity)
                        && dirty_id.relates_same_boundary(&entry.identity)
                        && !has_strict_value_descendant(dirty_id, &dirty.fields)
                });
            if direct_dirty || ancestor_struct_dirty {
                (entry.sync_value)(model);
            }
        }
    }

    /// Deduplicates or allocates a [`FieldSlot<M, V>`] under the owning scope's [`Owner`].
    pub(crate) fn get_or_create_field_slot<V>(
        &self,
        path: FieldPath<M, V>,
    ) -> Option<CopyValue<FieldSlot<M, V>>>
    where
        M: 'static,
        V: Clone + 'static,
    {
        let type_id = TypeId::of::<V>();
        {
            let slots = self.field_slots.borrow();
            for entry in slots.iter() {
                if entry.type_id == type_id
                    && entry.identity == *path.identity()
                    && (entry.path_eq)(&path as &dyn Any)
                    && let Some(cv) = entry.slot_any.downcast_ref::<CopyValue<FieldSlot<M, V>>>()
                {
                    return Some(*cv);
                }
            }
        }

        if !self.active.get() {
            return None;
        }

        let initial_value = {
            let core = self.core.borrow();
            path.get(core.values()).clone()
        };
        let subscribers = self
            .reactivity
            .borrow_mut()
            .field_value_subscribers(path.identity());

        let (cached_value, slot) = self.in_owner_scope(|| {
            let cached_value = CopyValue::new(initial_value);
            let slot = CopyValue::new(FieldSlot {
                path: path.clone(),
                cached_value,
                cached_read_signal: OnceCell::new(),
                subscribers,
            });
            (cached_value, slot)
        });

        let identity = path.identity().clone();
        let path_for_eq = path.clone();
        let path_for_sync = path;

        self.field_slots.borrow_mut().push(FieldSlotEntry {
            type_id,
            identity,
            slot_any: Box::new(slot),
            path_eq: Box::new(move |other| {
                other
                    .downcast_ref::<FieldPath<M, V>>()
                    .is_some_and(|rhs| *rhs == path_for_eq)
            }),
            sync_value: Box::new(move |model| {
                let next_val = path_for_sync.get(model).clone();
                let mut cv = cached_value;
                if let Ok(mut guard) = cv.try_write() {
                    *guard = next_val;
                }
            }),
        });

        Some(slot)
    }

    /// Deduplicates or allocates a [`CollectionSlot<M, I>`] under the owning scope's [`Owner`].
    pub(crate) fn get_or_create_collection_slot<I>(
        &self,
        path: CollectionPathKind<M, I>,
    ) -> Option<CopyValue<CollectionSlot<M, I>>>
    where
        M: 'static,
        I: 'static,
    {
        let type_id = TypeId::of::<I>();
        let identity = path.collection_identity().clone();
        {
            let slots = self.collection_slots.borrow();
            for entry in slots.iter() {
                if entry.type_id == type_id
                    && entry.identity == identity
                    && (entry.path_eq)(&path as &dyn Any)
                    && let Some(cv) = entry
                        .slot_any
                        .downcast_ref::<CopyValue<CollectionSlot<M, I>>>()
                {
                    return Some(*cv);
                }
            }
        }

        if !self.active.get() {
            return None;
        }

        let slot = self.in_owner_scope(|| CopyValue::new(CollectionSlot { path: path.clone() }));
        let path_for_eq = path;
        self.collection_slots.borrow_mut().push(CollectionSlotEntry {
            type_id,
            identity,
            slot_any: Box::new(slot),
            path_eq: Box::new(move |other| {
                other
                    .downcast_ref::<CollectionPathKind<M, I>>()
                    .is_some_and(|rhs| *rhs == path_for_eq)
            }),
        });

        Some(slot)
    }

    /// Deduplicates or allocates an [`ItemFieldSlot<M, V>`] under the owning scope's [`Owner`].
    pub(crate) fn get_or_create_item_field_slot<V>(
        &self,
        path: ItemPath<M, V>,
    ) -> Option<CopyValue<ItemFieldSlot<M, V>>>
    where
        M: 'static,
        V: 'static,
    {
        let type_id = TypeId::of::<V>();
        let identity = path.identity().clone();
        {
            let slots = self.item_field_slots.borrow();
            for entry in slots.iter() {
                if entry.type_id == type_id
                    && entry.identity == identity
                    && (entry.path_eq)(&path as &dyn Any)
                    && let Some(cv) = entry
                        .slot_any
                        .downcast_ref::<CopyValue<ItemFieldSlot<M, V>>>()
                {
                    return Some(*cv);
                }
            }
        }

        if !self.active.get() {
            return None;
        }

        let slot = self.in_owner_scope(|| CopyValue::new(ItemFieldSlot { path: path.clone() }));
        let path_for_eq = path;
        self.item_field_slots.borrow_mut().push(ItemFieldSlotEntry {
            type_id,
            identity,
            slot_any: Box::new(slot),
            path_eq: Box::new(move |other| {
                other
                    .downcast_ref::<ItemPath<M, V>>()
                    .is_some_and(|rhs| *rhs == path_for_eq)
            }),
        });

        Some(slot)
    }

    /// Phase 2: Executes host-neutral [`FormEffect`]s against [`TaskSpawner`] without holding a
    /// [`FormCore`] borrow.
    pub(crate) fn execute_effects(
        &self,
        runtime_cv: CopyValue<FormRuntime<M, E>>,
        namespace: NamespaceId,
        effects: &[FormEffect],
    ) where
        M: Clone + 'static,
        E: 'static,
    {
        if effects.is_empty() || !self.active.get() {
            return;
        }

        for effect in effects {
            match effect {
                FormEffect::CancelAsyncValidation { token } => {
                    let handle_id = self.active_async_tasks.borrow_mut().remove(token);
                    if let Some(handle_id) = handle_id {
                        self.tasks.borrow_mut().cancel(handle_id);
                    }
                }
                FormEffect::ScheduleAsyncValidation {
                    token,
                    target: _,
                    debounce_ms,
                } => {
                    // Cancel any stale task stored under this exact token if present.
                    if let Some(prev) = self.active_async_tasks.borrow_mut().remove(token) {
                        self.tasks.borrow_mut().cancel(prev);
                    }

                    let runner = self
                        .async_validators
                        .borrow()
                        .get(&token.validator_id)
                        .cloned();
                    let Some(runner) = runner else {
                        continue;
                    };

                    let token = *token;
                    let debounce_ms = *debounce_ms;
                    let sleep_fut = self.tasks.borrow().sleep_ms(debounce_ms);
                    let handle = FormHandle::from_raw(runtime_cv, namespace);

                    let task_fut = Box::pin(async move {
                        if debounce_ms > 0 {
                            sleep_fut.await;
                        }
                        let Some((start, model_snapshot)) =
                            handle.begin_async_validation_step(token)
                        else {
                            handle.forget_async_task_handle(token);
                            return;
                        };
                        let errors = runner(model_snapshot, start).await;
                        handle.complete_async_validation_step(token, errors);
                    });

                    let spawned_id = self.tasks.borrow_mut().spawn(task_fut);
                    if let Some(handle_id) = spawned_id {
                        self.active_async_tasks
                            .borrow_mut()
                            .insert(token, handle_id);
                    }
                }
                FormEffect::SubmitReady { .. } => {
                    // Handled after Phase 3 subscriber notification via `notify_submit_waiters`.
                }
            }
        }
    }

    /// Phase 4 helper: Clones matching listener callbacks while holding a brief `listeners` borrow.
    pub(crate) fn collect_matching_listeners(
        &self,
        dirty: &DirtySet,
    ) -> Vec<(FieldIdentity, Rc<RefCell<dyn FnMut() + 'static>>)> {
        let listeners = self.listeners.borrow();
        if listeners.is_empty() {
            return Vec::new();
        }
        let mut matched = Vec::new();
        for entry in listeners.iter() {
            let trigger = dirty.all_fields
                || dirty
                    .flags_for(&entry.target)
                    .intersects(FieldDirtyFlags::VALUE | FieldDirtyFlags::DRAFT);
            if trigger {
                matched.push((entry.target.clone(), Rc::clone(&entry.callback)));
            }
        }
        matched
    }

    /// Registers a field listener and returns its [`ListenerId`].
    pub(crate) fn add_listener(
        &self,
        target: FieldIdentity,
        callback: impl FnMut() + 'static,
    ) -> ListenerId {
        let raw = self.next_listener_id.get();
        self.next_listener_id.set(raw.saturating_add(1));
        let id = ListenerId(raw);
        self.listeners.borrow_mut().push(FieldListenerEntry {
            id,
            target,
            callback: Rc::new(RefCell::new(callback)),
        });
        id
    }

    /// Unregisters a previously registered field listener.
    pub(crate) fn remove_listener(&self, id: ListenerId) {
        self.listeners.borrow_mut().retain(|entry| entry.id != id);
    }

    /// Disposes the owning form runtime when the owning component unmounts.
    ///
    /// Marks `active = false`, bumps `submit_generation`, cancels every tracked task via
    /// `remove_future` / `cancel_all`, drains listeners, and resolves any pending submit waiters
    /// as [`SubmitWaitOutcome::Cancelled`].
    pub(crate) fn dispose_owner(&self) {
        if !self.active.replace(false) {
            return;
        }
        self.submit_generation
            .set(self.submit_generation.get().saturating_add(1));
        self.active_async_tasks.borrow_mut().clear();
        self.tasks.borrow_mut().cancel_all();
        self.listeners.borrow_mut().clear();
        let waiters: Vec<SubmitWaiterEntry> = self.submit_waiters.borrow_mut().drain(..).collect();
        for waiter in waiters {
            waiter.resolve(SubmitWaitOutcome::Cancelled);
        }
    }
}

struct ListenerDepthGuard<M: 'static, E: 'static> {
    runtime: CopyValue<FormRuntime<M, E>>,
    previous: usize,
}

impl<M: 'static, E: 'static> Drop for ListenerDepthGuard<M, E> {
    fn drop(&mut self) {
        if let Ok(rt) = self.runtime.try_read() {
            rt.listener_depth.set(self.previous);
        }
    }
}

impl<M: 'static, E: 'static> FormHandle<M, E> {
    /// Strict 4-phase borrow-drop commit pipeline:
    /// 1. Mutate `FormCore` + sync materialized `FieldSlot`s -> drop `FormCore` borrow.
    /// 2. Execute `FormEffects` against `TaskSpawner` -> drop task runner & runtime borrows.
    /// 3. Snapshot dirty `Subscribers` -> drop `FormReactivity` & runtime borrows -> `mark_dirty()`.
    /// 4. Clone matching listener callbacks -> drop all runtime borrows -> invoke via `try_borrow_mut()`.
    pub(crate) fn commit<R>(
        &self,
        mutate: impl FnOnce(&mut FormCore<M, E>) -> (R, FormEffects),
    ) -> Option<R>
    where
        M: Clone,
    {
        let (out, effects, wake_all_field_meta, form_version, generation, has_pending_async) = {
            let Ok(rt) = self.runtime.try_read() else {
                return None;
            };
            if !rt.active.get() {
                return None;
            }

            // Phase 1: Mutate FormCore & sync FieldSlots, then drop core borrow immediately.
            let (out, effects, wake_all_field_meta, form_version, has_pending_async) = {
                let mut core = rt.core.try_borrow_mut().expect(
                    "formoxus re-entrancy violation: FormCore is already mutably borrowed",
                );
                let prev_attempts = core.submission_attempts();
                let (out, effects) = mutate(&mut core);
                rt.sync_field_slots(&effects.dirty, core.values());
                let wake_all_field_meta = prev_attempts == 0 && core.submission_attempts() > 0;
                let form_version = core.form_version();
                let has_pending_async = core.is_validating()
                    || core.can_submit() == false && has_scheduled_or_running_async(&rt);
                (
                    out,
                    effects,
                    wake_all_field_meta,
                    form_version,
                    has_pending_async,
                )
            };

            // Phase 2: Execute FormEffects against TaskRunner, then drop tasks borrow.
            rt.execute_effects(self.runtime, self.namespace, &effects.effects);
            let generation = rt.submit_generation.get();

            (
                out,
                effects,
                wake_all_field_meta,
                form_version,
                generation,
                has_pending_async,
            )
        };
        // All runtime & RefCell borrows are DROPPED here!

        // Phase 3: Snapshot Subscribers from DirtySet, drop reactivity & runtime borrows, notify.
        let to_notify = {
            let Ok(rt) = self.runtime.try_read() else {
                return Some(out);
            };
            if !rt.active.get() {
                return Some(out);
            }
            let react = rt.reactivity.borrow();
            react.collect_dirty_subscribers(&effects.dirty, wake_all_field_meta)
        };
        for ctx in to_notify {
            ctx.mark_dirty();
        }

        // Resolve any managed-submit waiters outside of all FormRuntime borrows.
        self.resolve_submit_waiters(&effects, form_version, generation, has_pending_async);

        // Phase 4: Clone matching listener handles, drop all FormRuntime guards, invoke safely.
        let listeners = {
            let Ok(rt) = self.runtime.try_read() else {
                return Some(out);
            };
            if !rt.active.get() {
                return Some(out);
            }
            rt.collect_matching_listeners(&effects.dirty)
        };

        if !listeners.is_empty() {
            let depth = {
                let Ok(rt) = self.runtime.try_read() else {
                    return Some(out);
                };
                if !rt.active.get() {
                    return Some(out);
                }
                let next = rt.listener_depth.get() + 1;
                if next > MAX_LISTENER_DEPTH {
                    panic!(
                        "formoxus re-entrancy violation: field listener recursion exceeded limit ({MAX_LISTENER_DEPTH}); check for cyclic field listeners"
                    );
                }
                rt.listener_depth.set(next);
                next
            };
            let _depth_guard = ListenerDepthGuard {
                runtime: self.runtime,
                previous: depth - 1,
            };

            for (target, cb) in listeners {
                let Ok(mut f) = cb.try_borrow_mut() else {
                    panic!(
                        "formoxus re-entrancy violation: field listener for `{target}` re-entered itself synchronously"
                    );
                };
                (f)();
            }
        }

        Some(out)
    }

    fn resolve_submit_waiters(
        &self,
        effects: &FormEffects,
        current_version: u64,
        current_generation: u64,
        has_pending_async: bool,
    ) {
        let submit_ready_version = effects.effects.iter().find_map(|eff| match eff {
            FormEffect::SubmitReady { form_version } => Some(*form_version),
            _ => None,
        });

        let to_resolve: Vec<(SubmitWaiterEntry, SubmitWaitOutcome)> = {
            let Ok(rt) = self.runtime.try_read() else {
                return;
            };
            let mut waiters = rt.submit_waiters.borrow_mut();
            if waiters.is_empty() {
                return;
            }
            let active = rt.active.get();
            let mut resolved = Vec::new();
            let mut remaining = Vec::new();
            for waiter in waiters.drain(..) {
                if !active || waiter.generation != current_generation {
                    resolved.push((waiter, SubmitWaitOutcome::Cancelled));
                } else if Some(waiter.expected_version) == submit_ready_version {
                    resolved.push((waiter, SubmitWaitOutcome::Ready));
                } else if current_version != waiter.expected_version {
                    resolved.push((waiter, SubmitWaitOutcome::Cancelled));
                } else if !has_pending_async {
                    resolved.push((waiter, SubmitWaitOutcome::Blocked));
                } else {
                    remaining.push(waiter);
                }
            }
            *waiters = remaining;
            resolved
        };

        for (waiter, outcome) in to_resolve {
            waiter.resolve(outcome);
        }
    }

    pub(crate) fn begin_async_validation_step(
        &self,
        token: AsyncValidationToken,
    ) -> Option<(AsyncValidationStart, M)>
    where
        M: Clone,
    {
        self.commit(|core| match core.begin_async_validation(token) {
            Some((start, effects)) => {
                let snapshot = core.values().clone();
                (Some((start, snapshot)), effects)
            }
            None => (None, FormEffects::new()),
        })
        .flatten()
    }

    pub(crate) fn forget_async_task_handle(&self, token: AsyncValidationToken) {
        if let Ok(rt) = self.runtime.try_read()
            && let Some(handle_id) = rt.active_async_tasks.borrow_mut().remove(&token)
        {
            rt.tasks.borrow_mut().forget(handle_id);
        }
    }

    pub(crate) fn complete_async_validation_step(
        &self,
        token: AsyncValidationToken,
        errors: Vec<(ValidationTarget, E)>,
    ) where
        M: Clone,
    {
        self.forget_async_task_handle(token);
        let _ = self.commit(|core| {
            let effects = core.complete_async_validation(token, errors);
            ((), effects)
        });
    }
}

fn has_scheduled_or_running_async<M, E>(rt: &FormRuntime<M, E>) -> bool {
    !rt.active_async_tasks.borrow().is_empty()
}
