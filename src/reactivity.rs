//! Fine-grained reactive subscriber tracking driven strictly by [`formcore::DirtySet`].

use std::collections::{BTreeMap, HashSet};

use dioxus::core::{ReactiveContext, Subscribers};
use formcore::{DirtySet, FieldDirtyFlags, FieldIdentity};

/// Per-field subscriber buckets segmented by aspect so unrelated reads stay isolated.
#[derive(Clone, Default)]
pub struct FieldReactivity {
    /// Subscribers reading the field's typed value.
    pub value: Subscribers,
    /// Subscribers reading the field's raw draft or parse blocker state.
    pub draft: Subscribers,
    /// Subscribers reading the field's error list or validity.
    pub errors: Subscribers,
    /// Subscribers reading per-field metadata (`is_touched`, `is_blurred`, `is_validating`).
    pub meta: Subscribers,
    /// Subscribers reading collection structure (`len`, `items`, `index`, `is_first`, `is_last`).
    pub structure: Subscribers,
}

impl FieldReactivity {
    /// Creates an empty set of per-aspect subscriber buckets.
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribes `ctx` to each aspect indicated by `flags`.
    pub fn subscribe(&self, ctx: ReactiveContext, flags: FieldDirtyFlags) {
        if flags.contains(FieldDirtyFlags::VALUE) {
            ctx.subscribe(self.value.clone());
        }
        if flags.contains(FieldDirtyFlags::DRAFT) {
            ctx.subscribe(self.draft.clone());
        }
        if flags.contains(FieldDirtyFlags::ERRORS) {
            ctx.subscribe(self.errors.clone());
        }
        if flags.contains(FieldDirtyFlags::META) {
            ctx.subscribe(self.meta.clone());
        }
        if flags.contains(FieldDirtyFlags::STRUCTURE) {
            ctx.subscribe(self.structure.clone());
        }
    }

    /// Collects all subscribers matching `flags` into `out` without invoking them.
    pub fn collect_into(&self, flags: FieldDirtyFlags, out: &mut HashSet<ReactiveContext>) {
        if flags.contains(FieldDirtyFlags::VALUE) {
            collect_subscribers(&self.value, out);
        }
        if flags.contains(FieldDirtyFlags::DRAFT) {
            collect_subscribers(&self.draft, out);
        }
        if flags.contains(FieldDirtyFlags::ERRORS) {
            collect_subscribers(&self.errors, out);
        }
        if flags.contains(FieldDirtyFlags::META) {
            collect_subscribers(&self.meta, out);
        }
        if flags.contains(FieldDirtyFlags::STRUCTURE) {
            collect_subscribers(&self.structure, out);
        }
    }

    /// Collects all subscribers across every aspect into `out`.
    pub fn collect_all_into(&self, out: &mut HashSet<ReactiveContext>) {
        self.collect_into(FieldDirtyFlags::ALL, out);
    }
}

/// Form-wide lazy subscriber registry mapping [`DirtySet`] invalidations to `ReactiveContext`s.
///
/// Always snapshot subscribers with [`Self::collect_dirty_subscribers`], drop any borrow on
/// `FormReactivity` and `FormRuntime`, and only then call `ReactiveContext::mark_dirty()`.
#[derive(Clone, Default)]
pub struct FormReactivity {
    /// Subscribers reading form-level metadata (`is_dirty`, `is_touched`, `is_submitting`, etc.).
    pub form_meta: Subscribers,
    /// Subscribers reading form-level errors (`form_errors`, `visible_errors`).
    pub form_errors: Subscribers,
    /// Subscribers reading the whole model (`values()`).
    pub all_values: Subscribers,
    /// Lazy per-identity subscriber buckets ordered for `O(log N + K)` subtree range scans.
    pub fields: BTreeMap<FieldIdentity, FieldReactivity>,
}

impl FormReactivity {
    /// Creates an empty [`FormReactivity`] registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribes the current [`ReactiveContext`] (if any) to form-level metadata.
    pub fn subscribe_form_meta(&self) {
        if let Some(ctx) = ReactiveContext::current() {
            ctx.subscribe(self.form_meta.clone());
        }
    }

    /// Subscribes the current [`ReactiveContext`] (if any) to form-level errors.
    pub fn subscribe_form_errors(&self) {
        if let Some(ctx) = ReactiveContext::current() {
            ctx.subscribe(self.form_errors.clone());
        }
    }

    /// Subscribes the current [`ReactiveContext`] (if any) to whole-form value reads.
    pub fn subscribe_all_values(&self) {
        if let Some(ctx) = ReactiveContext::current() {
            ctx.subscribe(self.all_values.clone());
        }
    }

    /// Ensures a [`FieldReactivity`] bucket exists for `id` and returns a mutable reference.
    pub fn field_entry(&mut self, id: &FieldIdentity) -> &mut FieldReactivity {
        if !self.fields.contains_key(id) {
            self.fields.insert(id.clone(), FieldReactivity::new());
        }
        self.fields.get_mut(id).expect("inserted above")
    }

    /// Returns a cloned handle to the value [`Subscribers`] list for `id` (creating it lazily).
    pub fn field_value_subscribers(&mut self, id: &FieldIdentity) -> Subscribers {
        self.field_entry(id).value.clone()
    }

    /// Subscribes the current [`ReactiveContext`] (if any) to the specified `flags` on `id`.
    pub fn subscribe_field(&mut self, id: &FieldIdentity, flags: FieldDirtyFlags) {
        let Some(ctx) = ReactiveContext::current() else {
            return;
        };
        self.field_entry(id).subscribe(ctx, flags);
    }

    /// Snapshots all [`ReactiveContext`]s invalidated by `dirty` into a deduplicated `Vec`.
    ///
    /// Does NOT invoke `mark_dirty()` while `FormReactivity` is borrowed; callers must drop all
    /// runtime borrows before notifying the returned contexts.
    pub fn collect_dirty_subscribers(
        &self,
        dirty: &DirtySet,
        wake_all_field_meta: bool,
    ) -> Vec<ReactiveContext> {
        if dirty.is_empty() && !wake_all_field_meta {
            return Vec::new();
        }

        let mut out = HashSet::new();

        if dirty.form_meta {
            collect_subscribers(&self.form_meta, &mut out);
        }
        if dirty.form_errors {
            collect_subscribers(&self.form_errors, &mut out);
        }
        if wake_all_field_meta {
            for entry in self.fields.values() {
                collect_subscribers(&entry.meta, &mut out);
            }
        }

        if dirty.all_fields {
            collect_subscribers(&self.all_values, &mut out);
            for entry in self.fields.values() {
                entry.collect_all_into(&mut out);
            }
            return out.into_iter().collect();
        }

        let mut any_value_or_structure = false;

        for (id, flags) in &dirty.fields {
            if flags.intersects(FieldDirtyFlags::VALUE | FieldDirtyFlags::STRUCTURE) {
                any_value_or_structure = true;
            }
            if let Some(entry) = self.fields.get(id) {
                entry.collect_into(*flags, &mut out);
            }

            // If a struct field itself was directly overwritten (no strict descendant with
            // `FieldDirtyFlags::VALUE` in `dirty.fields`), wake descendant value readers within
            // the same item boundary without crossing `IdentitySegment::Item(_)` boundaries.
            if flags.contains(FieldDirtyFlags::VALUE)
                && !has_strict_value_descendant(id, &dirty.fields)
            {
                for (child_id, child_entry) in id.subtree_range(&self.fields) {
                    if child_id != id && id.relates_same_boundary(child_id) {
                        collect_subscribers(&child_entry.value, &mut out);
                    }
                }
            }
        }

        for (container, sub_flags) in &dirty.subtrees {
            if sub_flags.intersects(FieldDirtyFlags::VALUE | FieldDirtyFlags::STRUCTURE) {
                any_value_or_structure = true;
            }
            for (_, entry) in container.subtree_range(&self.fields) {
                entry.collect_into(*sub_flags, &mut out);
            }
        }

        if any_value_or_structure {
            collect_subscribers(&self.all_values, &mut out);
        }

        out.into_iter().collect()
    }
}

fn collect_subscribers(subs: &Subscribers, out: &mut HashSet<ReactiveContext>) {
    subs.visit(|ctx| {
        out.insert(*ctx);
    });
}

pub(crate) fn has_strict_value_descendant(
    container: &FieldIdentity,
    fields: &BTreeMap<FieldIdentity, FieldDirtyFlags>,
) -> bool {
    container
        .subtree_range(fields)
        .any(|(candidate, flags)| candidate != container && flags.contains(FieldDirtyFlags::VALUE))
}
