//! `FM-FX-03`: Drop Safety, `Runtime::in_scope` & WASM/Native Purity tests.

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::core::{Runtime, VirtualDom};
use dioxus::prelude::*;
use formoxus::{
    ErrorSource, FieldHandle, FormHandle, FormModel, FormProvider, InlineTestSpawner,
    ManagedSubmitResult, SubmissionOutcome, ValidationTrigger, use_form, use_form_context,
    use_form_with_spawner,
};

use crate::support::{TwoFieldModel, block_on, render_now};

#[test]
fn fm_fx_03_child_unmount_keeps_parent_active_and_async_running() {
    let spawner = InlineTestSpawner::new();
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));
    let show_child_sig: Rc<RefCell<Option<Signal<bool>>>> = Rc::new(RefCell::new(None));
    let child_saw_context = Rc::new(RefCell::new(false));

    #[derive(Props, Clone)]
    struct ChildProps {
        child_saw_context: Rc<RefCell<bool>>,
    }
    impl PartialEq for ChildProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn child_view(props: ChildProps) -> Element {
        let form = use_form_context::<TwoFieldModel, String>();
        assert!(form.is_active());
        *props.child_saw_context.borrow_mut() = true;
        rsx! { span { "child" } }
    }

    #[derive(Props, Clone)]
    struct AppProps {
        spawner: InlineTestSpawner,
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
        show_child_sig: Rc<RefCell<Option<Signal<bool>>>>,
        child_saw_context: Rc<RefCell<bool>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let show_child = use_signal(|| true);
        *props.show_child_sig.borrow_mut() = Some(show_child);

        let sp = props.spawner.clone();
        let form = use_form_with_spawner(TwoFieldModel::default, |_| {}, move || sp);
        use_hook(move || {
            form.register_async_field_validator(
                TwoFieldModel::fields().a().identity().clone(),
                ValidationTrigger::CHANGE,
                100,
                false,
                |model, _start| async move {
                    if model.a == "taken" {
                        vec!["already taken".to_owned()]
                    } else {
                        vec![]
                    }
                },
            );
        });
        *props.captured_form.borrow_mut() = Some(form);

        rsx! {
            FormProvider {
                form,
                if show_child() {
                    child_view { child_saw_context: Rc::clone(&props.child_saw_context) }
                }
            }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            spawner: spawner.clone(),
            captured_form: Rc::clone(&captured_form),
            show_child_sig: Rc::clone(&show_child_sig),
            child_saw_context: Rc::clone(&child_saw_context),
        },
    );
    dom.rebuild_in_place();
    assert!(*child_saw_context.borrow());

    let form = captured_form.borrow().expect("form mounted");
    let field_a = form.field(TwoFieldModel::fields().a());
    field_a.set_value("taken".to_owned());
    assert_eq!(spawner.pending_task_count(), 1);

    // Unmount child component while async validation is debouncing.
    let mut show_child = show_child_sig.borrow().expect("signal");
    show_child.set(false);
    render_now(&mut dom);

    // Parent form MUST stay active and complete its in-flight async validation!
    assert!(form.is_active());
    assert_eq!(spawner.pending_task_count(), 1);

    spawner.advance_ms(100);
    assert_eq!(spawner.pending_task_count(), 0);
    assert_eq!(field_a.visible_errors(), vec!["already taken".to_owned()]);
}

#[test]
fn fm_fx_03_owner_unmount_cancels_tasks_and_late_handles_noop_safely() {
    let spawner = InlineTestSpawner::new();
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));
    let captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>> =
        Rc::new(RefCell::new(None));
    let show_owner_sig: Rc<RefCell<Option<Signal<bool>>>> = Rc::new(RefCell::new(None));
    let validator_ran = Rc::new(RefCell::new(0usize));

    #[derive(Props, Clone)]
    struct OwnerProps {
        spawner: InlineTestSpawner,
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
        captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>>,
        validator_ran: Rc<RefCell<usize>>,
    }
    impl PartialEq for OwnerProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn form_owner(props: OwnerProps) -> Element {
        let sp = props.spawner.clone();
        let form = use_form_with_spawner(TwoFieldModel::default, |_| {}, move || sp);
        let ran = Rc::clone(&props.validator_ran);
        use_hook(move || {
            form.register_async_field_validator(
                TwoFieldModel::fields().a().identity().clone(),
                ValidationTrigger::CHANGE,
                250,
                false,
                move |_model, _start| {
                    let ran = Rc::clone(&ran);
                    async move {
                        *ran.borrow_mut() += 1;
                        vec!["late error".to_owned()]
                    }
                },
            );
        });
        let field_a = form.field(TwoFieldModel::fields().a());
        *props.captured_form.borrow_mut() = Some(form);
        *props.captured_field.borrow_mut() = Some(field_a);
        rsx! { div { "owner" } }
    }

    #[derive(Props, Clone)]
    struct HostProps {
        spawner: InlineTestSpawner,
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
        captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>>,
        show_owner_sig: Rc<RefCell<Option<Signal<bool>>>>,
        validator_ran: Rc<RefCell<usize>>,
    }
    impl PartialEq for HostProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn host(props: HostProps) -> Element {
        let show = use_signal(|| true);
        *props.show_owner_sig.borrow_mut() = Some(show);
        rsx! {
            if show() {
                form_owner {
                    spawner: props.spawner.clone(),
                    captured_form: Rc::clone(&props.captured_form),
                    captured_field: Rc::clone(&props.captured_field),
                    validator_ran: Rc::clone(&props.validator_ran),
                }
            }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        host,
        HostProps {
            spawner: spawner.clone(),
            captured_form: Rc::clone(&captured_form),
            captured_field: Rc::clone(&captured_field),
            show_owner_sig: Rc::clone(&show_owner_sig),
            validator_ran: Rc::clone(&validator_ran),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    let field_a = captured_field.borrow().expect("field mounted");
    field_a.set_value("pending".to_owned());
    assert_eq!(spawner.pending_task_count(), 1);

    // Unmount the owning component BEFORE the debounce timer fires.
    let mut show = show_owner_sig.borrow().expect("show signal");
    show.set(false);
    render_now(&mut dom);

    assert!(!form.is_active());
    assert_eq!(spawner.pending_task_count(), 0);
    assert!(spawner.total_cancelled() >= 1);

    // Advance virtual clock — cancelled validator must never run.
    spawner.advance_ms(500);
    assert_eq!(*validator_ran.borrow(), 0);

    // Every late handle operation must be a clean no-op with zero panic.
    form.set_value(&TwoFieldModel::fields().a(), "late".to_owned());
    field_a.set_value("late2".to_owned());
    field_a.set_from_str("late3", |s| Ok(s.to_owned()));
    field_a.blur();
    field_a.touch();
    field_a.set_error("late err".to_owned());
    field_a.clear_error(Some(ErrorSource::Manual));
    form.reset();

    assert!(field_a.try_value().is_none());
    assert_eq!(field_a.draft_or_display(), "");
    assert!(field_a.errors().is_empty());
    assert!(field_a.visible_errors().is_empty());
    assert!(field_a.first_visible_error().is_none());
    assert!(!field_a.is_invalid_visible());
    assert!(!field_a.is_dirty());
    assert!(!field_a.is_touched());
    assert!(!field_a.is_validating());
    assert!(!form.is_dirty());
    assert!(!form.can_submit());

    let late_submit = block_on(form.submit(|_| async { SubmissionOutcome::Accepted }));
    assert_eq!(late_submit, ManagedSubmitResult::Cancelled);
}

#[test]
fn fm_fx_03_out_of_scope_set_value_spawns_debounced_validator_via_in_scope() {
    let captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>> =
        Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        // Uses production `DioxusTaskRunner` + `futures-timer`.
        let form = use_form(TwoFieldModel::default);
        use_hook(move || {
            form.register_async_field_validator(
                TwoFieldModel::fields().a().identity().clone(),
                ValidationTrigger::CHANGE,
                15,
                false,
                |model, _start| async move {
                    if model.a == "external_invalid" {
                        vec!["async rejected from outside scope".to_owned()]
                    } else {
                        vec![]
                    }
                },
            );
        });
        let field_a = form.field(TwoFieldModel::fields().a());
        *props.captured_field.borrow_mut() = Some(field_a);
        let err = field_a.first_visible_error().unwrap_or_default();
        let validating = field_a.is_validating();
        rsx! { div { "{err}:{validating}" } }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_field: Rc::clone(&captured_field),
        },
    );
    dom.rebuild_in_place();

    let field_a = captured_field.borrow().expect("field mounted");

    // Explicitly verify we are COMPLETELY outside any active Dioxus Runtime/Scope
    // (simulating an `oxidase` / host callback).
    assert!(
        Runtime::try_current().is_none(),
        "must invoke set_value outside any active Dioxus runtime"
    );

    // Must safely enter `Weak<Runtime>::in_scope(owner_scope, || dioxus::core::spawn(...))`
    // and schedule the `futures-timer` debounced async validation task!
    field_a.set_value("external_invalid".to_owned());

    // Drive the VirtualDom until the real `futures-timer` debounce completes and error lands.
    block_on(async {
        for _ in 0..8 {
            if !field_a.visible_errors().is_empty() {
                break;
            }
            dom.wait_for_work().await;
            render_now(&mut dom);
        }
    });

    assert_eq!(
        field_a.visible_errors(),
        vec!["async rejected from outside scope".to_owned()]
    );
    // Regression check: completed tasks must be forgotten from `DioxusTaskRunner::tasks`
    // so finished `Task` handles do not accumulate until owner unmount.
    assert_eq!(
        field_a.form().tracked_task_count(),
        0,
        "completed async validation task handle must be removed from DioxusTaskRunner::tasks"
    );

    // Trigger a second completed run to confirm count returns to 0 repeatedly.
    field_a.set_value("external_ok".to_owned());
    block_on(async {
        for _ in 0..8 {
            if field_a.visible_errors().is_empty() && field_a.form().tracked_task_count() == 0 {
                break;
            }
            dom.wait_for_work().await;
            render_now(&mut dom);
        }
    });
    assert!(field_a.visible_errors().is_empty());
    assert_eq!(field_a.form().tracked_task_count(), 0);
}

#[test]
fn fm_fx_03_owner_unmount_cancels_real_dioxus_task_runner_tasks() {
    let captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>> =
        Rc::new(RefCell::new(None));
    let show_owner_sig: Rc<RefCell<Option<Signal<bool>>>> = Rc::new(RefCell::new(None));
    let validator_ran = Rc::new(RefCell::new(0usize));

    #[derive(Props, Clone)]
    struct OwnerProps {
        captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>>,
        validator_ran: Rc<RefCell<usize>>,
    }
    impl PartialEq for OwnerProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn form_owner(props: OwnerProps) -> Element {
        let form = use_form(TwoFieldModel::default);
        let ran = Rc::clone(&props.validator_ran);
        use_hook(move || {
            form.register_async_field_validator(
                TwoFieldModel::fields().a().identity().clone(),
                ValidationTrigger::CHANGE,
                25,
                false,
                move |_model, _start| {
                    let ran = Rc::clone(&ran);
                    async move {
                        *ran.borrow_mut() += 1;
                        vec!["should be cancelled".to_owned()]
                    }
                },
            );
        });
        *props.captured_field.borrow_mut() = Some(form.field(TwoFieldModel::fields().a()));
        rsx! { div { "real-runner-owner" } }
    }

    #[derive(Props, Clone)]
    struct HostProps {
        captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>>,
        show_owner_sig: Rc<RefCell<Option<Signal<bool>>>>,
        validator_ran: Rc<RefCell<usize>>,
    }
    impl PartialEq for HostProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn host(props: HostProps) -> Element {
        let show = use_signal(|| true);
        *props.show_owner_sig.borrow_mut() = Some(show);
        rsx! {
            if show() {
                form_owner {
                    captured_field: Rc::clone(&props.captured_field),
                    validator_ran: Rc::clone(&props.validator_ran),
                }
            }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        host,
        HostProps {
            captured_field: Rc::clone(&captured_field),
            show_owner_sig: Rc::clone(&show_owner_sig),
            validator_ran: Rc::clone(&validator_ran),
        },
    );
    dom.rebuild_in_place();

    let field_a = captured_field.borrow().expect("field mounted");
    assert!(Runtime::try_current().is_none());
    field_a.set_value("debouncing".to_owned());

    // Immediately unmount the owning component -> `remove_future` cancels the pending Dioxus Task.
    let mut show = show_owner_sig.borrow().expect("show signal");
    show.set(false);
    render_now(&mut dom);

    // Late write from outside scope must NOT panic on dead `ScopeId`.
    assert!(Runtime::try_current().is_none());
    field_a.set_value("after_unmount".to_owned());

    // Wait past the 25ms debounce to confirm the removed task never executes.
    block_on(futures_timer::Delay::new(std::time::Duration::from_millis(45)));
    render_now(&mut dom);
    assert_eq!(*validator_ran.borrow(), 0);
}
