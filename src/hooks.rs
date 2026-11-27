//! Dioxus hooks (`use_form`, `use_form_with`, `use_form_context`, `use_field_listener`)
//! and `FormProvider` component with owner-only drop safety and zero `Option<EventHandler>` traps.

use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;

use dioxus::core::{
    ComponentBuilderOutput, ComponentBuilderRender, ComponentFunction, Element, Properties,
    VComponent, use_drop, use_hook, use_hook_with_cleanup,
};
use dioxus::hooks::{try_use_context, use_context, use_context_provider};
use formcore::{FieldIdentity, FormCore};

use crate::handles::{FieldHandle, FormHandle};
use crate::tasks::{DioxusTaskRunner, TaskSpawner};

/// Creates and owns a headless form with the default `String` error type.
///
/// Cleanup (`active = false`, task cancellation via `remove_future`) is registered strictly on
/// the owning component via `use_hook_with_cleanup`. Passing the returned `Copy` [`FormHandle`]
/// to child components never causes child unmounts to dispose the form.
pub fn use_form<M>(initial: impl FnOnce() -> M) -> FormHandle<M, String>
where
    M: Clone + 'static,
{
    use_form_with(initial, |_| {})
}

/// Creates and owns a headless form with `String` errors and an initialization configurator.
pub fn use_form_with<M>(
    initial: impl FnOnce() -> M,
    configure: impl FnOnce(&mut FormCore<M, String>),
) -> FormHandle<M, String>
where
    M: Clone + 'static,
{
    use_form_with_error(initial, configure)
}

/// Creates and owns a headless form with an explicit error type `E` and configurator.
pub fn use_form_with_error<M, E>(
    initial: impl FnOnce() -> M,
    configure: impl FnOnce(&mut FormCore<M, E>),
) -> FormHandle<M, E>
where
    M: Clone + 'static,
    E: 'static,
{
    use_hook_with_cleanup(
        move || {
            let mut core = FormCore::new_with_error(initial());
            configure(&mut core);
            let active = Rc::new(Cell::new(true));
            let runner = DioxusTaskRunner::for_current_scope(Rc::clone(&active));
            FormHandle::new_in_current_scope(core, runner, active)
        },
        |handle| {
            handle.dispose_owner();
        },
    )
}

/// Creates and owns a headless form using a custom [`TaskSpawner`] (e.g., [`crate::InlineTestSpawner`]).
pub fn use_form_with_spawner<M, E, S>(
    initial: impl FnOnce() -> M,
    configure: impl FnOnce(&mut FormCore<M, E>),
    spawner: impl FnOnce() -> S,
) -> FormHandle<M, E>
where
    M: Clone + 'static,
    E: 'static,
    S: TaskSpawner,
{
    use_hook_with_cleanup(
        move || {
            let mut core = FormCore::new_with_error(initial());
            configure(&mut core);
            let active = Rc::new(Cell::new(true));
            FormHandle::new_in_current_scope(core, spawner(), active)
        },
        |handle| {
            handle.dispose_owner();
        },
    )
}

/// Provides `form` into Dioxus component context for descendant components.
pub fn use_form_provider<M: 'static, E: 'static>(form: FormHandle<M, E>) -> FormHandle<M, E> {
    use_context_provider(|| form)
}

/// Consumes a [`FormHandle<M, E>`] provided by an ancestor [`FormProvider`] or [`use_form_provider`].
pub fn use_form_context<M: 'static, E: 'static>() -> FormHandle<M, E> {
    use_context::<FormHandle<M, E>>()
}

/// Fallibly consumes a [`FormHandle<M, E>`] from ancestor context, returning `None` if absent.
pub fn try_use_form_context<M: 'static, E: 'static>() -> Option<FormHandle<M, E>> {
    try_use_context::<FormHandle<M, E>>()
}

/// Registers a listener invoked during Phase 4 whenever `field`'s value or raw draft changes.
///
/// Automatically unregisters when the calling component unmounts, without affecting the owning form.
pub fn use_field_listener<M, V, E, F>(field: FieldHandle<M, V, E>, callback: F)
where
    M: 'static,
    V: 'static,
    E: 'static,
    F: FnMut() + 'static,
{
    let id = use_hook(move || field.register_listener(callback));
    use_drop(move || {
        if let Some(listener_id) = id {
            field.form().unregister_field_listener(listener_id);
        }
    });
}

/// Registers a listener for an arbitrary [`FieldIdentity`] (including nested collection items).
///
/// Automatically unregisters when the calling component unmounts.
pub fn use_identity_listener<M, E, F>(form: FormHandle<M, E>, target: FieldIdentity, callback: F)
where
    M: 'static,
    E: 'static,
    F: FnMut() + 'static,
{
    let id = use_hook(move || form.register_field_listener(target, callback));
    use_drop(move || {
        if let Some(listener_id) = id {
            form.unregister_field_listener(listener_id);
        }
    });
}

// =============================================================================
// FormProvider Component (hand-written Properties — zero dioxus-macro / Option<EventHandler> dep)
// =============================================================================

/// Properties for [`FormProvider`].
///
/// Stores only a `Copy + PartialEq` [`FormHandle`] and `children: Element`, avoiding Dioxus
/// `#5894` (`Option<EventHandler>` mutation traps) and requiring zero `dioxus/macro` feature.
pub struct FormProviderProps<M, E = String> {
    /// Form handle to provide to descendant components via Dioxus context.
    pub form: FormHandle<M, E>,
    /// Child subtree rendered inside the provider scope.
    pub children: Element,
}

impl<M, E> Clone for FormProviderProps<M, E> {
    fn clone(&self) -> Self {
        Self {
            form: self.form,
            children: self.children.clone(),
        }
    }
}

impl<M, E> PartialEq for FormProviderProps<M, E> {
    fn eq(&self, other: &Self) -> bool {
        self.form == other.form && self.children == other.children
    }
}

/// Typed field builder for [`FormProviderProps`].
#[must_use]
pub struct FormProviderPropsBuilder<M, E, Fields> {
    fields: Fields,
    _marker: PhantomData<fn() -> (M, E)>,
}

impl<M, E, Children> FormProviderPropsBuilder<M, E, ((), Children)> {
    /// Sets the `form` handle prop.
    pub fn form(
        self,
        form: FormHandle<M, E>,
    ) -> FormProviderPropsBuilder<M, E, ((FormHandle<M, E>,), Children)> {
        let (_, children) = self.fields;
        FormProviderPropsBuilder {
            fields: ((form,), children),
            _marker: PhantomData,
        }
    }
}

impl<M, E, FormField> FormProviderPropsBuilder<M, E, (FormField, ())> {
    /// Sets the `children` element prop.
    pub fn children(
        self,
        children: Element,
    ) -> FormProviderPropsBuilder<M, E, (FormField, (Element,))> {
        let (form, _) = self.fields;
        FormProviderPropsBuilder {
            fields: (form, (children,)),
            _marker: PhantomData,
        }
    }
}

impl<M, E> FormProviderPropsBuilder<M, E, ((FormHandle<M, E>,), (Element,))> {
    /// Finalizes [`FormProviderProps`].
    pub fn build(self) -> FormProviderProps<M, E> {
        let ((form,), (children,)) = self.fields;
        FormProviderProps { form, children }
    }
}

/// Component-aware builder for [`FormProvider`] compatible with Dioxus `0.8` `rsx!`.
#[must_use]
pub struct FormProviderComponentBuilder<RenderFn, Marker, M, E, Fields> {
    render_fn: RenderFn,
    builder: FormProviderPropsBuilder<M, E, Fields>,
    _marker: PhantomData<Marker>,
}

impl<RenderFn, Marker, M, E, Children>
    FormProviderComponentBuilder<RenderFn, Marker, M, E, ((), Children)>
{
    /// Sets the `form` handle prop.
    pub fn form(
        self,
        form: FormHandle<M, E>,
    ) -> FormProviderComponentBuilder<RenderFn, Marker, M, E, ((FormHandle<M, E>,), Children)> {
        FormProviderComponentBuilder {
            render_fn: self.render_fn,
            builder: self.builder.form(form),
            _marker: PhantomData,
        }
    }
}

impl<RenderFn, Marker, M, E, FormField>
    FormProviderComponentBuilder<RenderFn, Marker, M, E, (FormField, ())>
{
    /// Sets the `children` element prop.
    pub fn children(
        self,
        children: Element,
    ) -> FormProviderComponentBuilder<RenderFn, Marker, M, E, (FormField, (Element,))> {
        FormProviderComponentBuilder {
            render_fn: self.render_fn,
            builder: self.builder.children(children),
            _marker: PhantomData,
        }
    }
}

impl<RenderFn, Marker, M, E>
    FormProviderComponentBuilder<RenderFn, Marker, M, E, ((FormHandle<M, E>,), (Element,))>
{
    /// Finalizes [`FormProvider`] into a [`ComponentBuilderOutput`].
    pub fn build(self) -> ComponentBuilderOutput<RenderFn, FormProviderProps<M, E>, Marker> {
        ComponentBuilderOutput::new(self.render_fn, self.builder.build())
    }
}

impl<M: 'static, E: 'static> Properties for FormProviderProps<M, E> {
    type ComponentBuilder<RenderFn, Marker> =
        FormProviderComponentBuilder<RenderFn, Marker, M, E, ((), ())>;

    fn component_builder<RenderFn, Marker>(
        render_fn: RenderFn,
    ) -> Self::ComponentBuilder<RenderFn, Marker> {
        FormProviderComponentBuilder {
            render_fn,
            builder: FormProviderPropsBuilder {
                fields: ((), ()),
                _marker: PhantomData,
            },
            _marker: PhantomData,
        }
    }

    fn memoize(&mut self, other: &Self) -> bool {
        let equal = self == other;
        self.form = other.form;
        self.children = other.children.clone();
        equal
    }
}

impl<RenderFn, Marker, M: 'static, E: 'static> ComponentBuilderRender<RenderFn, Marker>
    for FormProviderProps<M, E>
where
    RenderFn: ComponentFunction<FormProviderProps<M, E>, Marker>,
    Marker: 'static,
{
    fn into_vcomponent(self, render_fn: RenderFn) -> VComponent {
        <Self as Properties>::into_vcomponent(self, render_fn)
    }
}

/// Scoped context provider component supplying a [`FormHandle<M, E>`] to descendants via
/// [`use_form_context`].
///
/// Unmounting [`FormProvider`] does NOT dispose the provided [`FormHandle`] when the handle is
/// owned by a parent component.
#[allow(non_snake_case)]
pub fn FormProvider<M: 'static, E: 'static>(props: FormProviderProps<M, E>) -> Element {
    use_context_provider(|| props.form);
    props.children
}
