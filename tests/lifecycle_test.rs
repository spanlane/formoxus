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

use crate::support::{ListFormModel, RowModel, TwoFieldModel, block_on, render_now};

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

#[test]
fn fm_fx_04_collection_and_item_field_visible_errors_respect_revalidate_logic() {
    let captured_form: Rc<RefCell<Option<FormHandle<ListFormModel>>>> = Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<ListFormModel>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = formoxus::use_form_with(
            || ListFormModel {
                heading: "Order".to_owned(),
                rows: vec![RowModel {
                    title: "Initial".to_owned(),
                    qty: 1,
                }],
            },
            |core| {
                core.set_validation_logic(formoxus::ValidationLogic::Revalidate {
                    before_submit: formoxus::RevalidateTrigger::Submit,
                    after_submit: formoxus::RevalidateTrigger::Change,
                });
                core.register_sync_form_validator(formoxus::ValidationTrigger::DYNAMIC, |ctx| {
                    let mut errs = Vec::new();
                    if ctx.form().rows.len() < 2 {
                        errs.push((
                            formoxus::ValidationTarget::Field(
                                ListFormModel::fields().rows().identity().clone(),
                            ),
                            "at least 2 rows required".to_owned(),
                        ));
                    }
                    if let Some(ids) = ctx
                        .collections()
                        .live_ids(ListFormModel::fields().rows().identity())
                    {
                        for (idx, item_id) in ids.iter().enumerate() {
                            if let Some(row) = ctx.form().rows.get(idx)
                                && row.title.trim().is_empty()
                            {
                                let title_id = ListFormModel::fields()
                                    .rows()
                                    .item(*item_id)
                                    .join(RowModel::fields().title())
                                    .identity()
                                    .clone();
                                errs.push((
                                    formoxus::ValidationTarget::Field(title_id),
                                    "title required".to_owned(),
                                ));
                            }
                        }
                    }
                    errs
                });
            },
        );
        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div { "fm-fx-04-visible" } }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    let rows = form.collection(ListFormModel::fields().rows());
    let first_item = rows.items()[0];
    let title = first_item.field(RowModel::fields().title());

    // Edit before attempt 1 under Revalidate { before_submit: Submit, after_submit: Change }:
    // DYNAMIC validation stays silent before attempt 1, so visible_errors() and is_invalid_visible()
    // must both report empty / false.
    title.set_value(String::new());
    assert!(!rows.is_invalid_visible());
    assert!(rows.visible_errors().is_empty());
    assert!(!title.is_invalid_visible());
    assert!(title.visible_errors().is_empty());

    // Attempt 1 triggers validation -> both collection and item field report visible errors.
    let blocked = block_on(form.submit(|_| async { SubmissionOutcome::Accepted }));
    assert!(matches!(blocked, ManagedSubmitResult::Blocked(_)));
    assert_eq!(form.submission_attempts(), 1);

    assert!(rows.is_invalid_visible());
    assert_eq!(rows.visible_errors(), vec!["at least 2 rows required".to_owned()]);
    assert!(title.is_invalid_visible());
    assert_eq!(title.visible_errors(), vec!["title required".to_owned()]);

    // After attempt 1, editing revalidates on Change and clears the item-field error.
    title.set_value("Fixed".to_owned());
    assert!(!title.is_invalid_visible());
    assert!(title.visible_errors().is_empty());

    // Appending a second row clears the collection error.
    rows.append(RowModel {
        title: "Second".to_owned(),
        qty: 2,
    });
    assert!(!rows.is_invalid_visible());
    assert!(rows.visible_errors().is_empty());
}

#[test]
fn fm_fx_04_item_field_handle_parity_with_field_handle() {
    let captured_form: Rc<RefCell<Option<FormHandle<ListFormModel>>>> = Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<ListFormModel>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = formoxus::use_form(|| ListFormModel {
            heading: "Order".to_owned(),
            rows: vec![RowModel {
                title: "Widget".to_owned(),
                qty: 5,
            }],
        });
        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div { "fm-fx-04-parity" } }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    let rows = form.collection(ListFormModel::fields().rows());
    let first_item = rows.items()[0];
    let qty = first_item.field(RowModel::fields().qty());

    // 1. register_listener
    let listener_hits = Rc::new(RefCell::new(0usize));
    let hits_clone = Rc::clone(&listener_hits);
    let listener_id = qty
        .register_listener(move || {
            *hits_clone.borrow_mut() += 1;
        })
        .expect("listener registered");

    // 2. set_from_str_parse + has_parse_blocker + raw_draft_text
    assert!(!qty.has_parse_blocker());
    assert_eq!(qty.raw_draft_text(), None);

    // Note: u32::from_str returns ParseIntError which doesn't impl Into<String>, so test
    // set_from_str_parse on String (where Infallible -> String? No, use a String item field or
    // check FieldHandle::set_from_str_parse). Wait: for String, <String as FromStr>::Err is
    // Infallible which does not impl Into<String>, so let's test custom error type or FromStr
    // on a dedicated model below, and test set_from_str + raw_draft_text + clear_clean_raw_draft here.
    assert!(qty.set_from_str("abc", |raw| {
        raw.parse::<u32>().map_err(|_| "invalid int".to_owned())
    }));
    assert!(qty.has_parse_blocker());
    assert_eq!(qty.raw_draft_text().as_deref(), Some("abc"));
    assert_eq!(qty.value(), Some(5));
    assert_eq!(*listener_hits.borrow(), 1);

    // Valid raw text with leading zeros -> clean raw draft preserved until clear_clean_raw_draft.
    assert!(qty.set_from_str("007", |raw| {
        raw.parse::<u32>().map_err(|_| "invalid int".to_owned())
    }));
    assert!(!qty.has_parse_blocker());
    assert_eq!(qty.raw_draft_text().as_deref(), Some("007"));
    assert_eq!(qty.value(), Some(7));
    assert_eq!(qty.draft_or_display(), "007");
    assert_eq!(*listener_hits.borrow(), 2);

    // 3. clear_clean_raw_draft (marks DRAFT dirty -> triggers listener a 3rd time)
    qty.clear_clean_raw_draft();
    assert_eq!(qty.raw_draft_text(), None);
    assert_eq!(qty.draft_or_display(), "7");
    assert_eq!(*listener_hits.borrow(), 3);

    // 4. is_blurred
    assert!(!qty.is_blurred());
    qty.blur();
    assert!(qty.is_blurred());

    // 5. set_error_with_source
    qty.set_error_with_source(ErrorSource::Server, "server qty rejected".to_owned());
    assert_eq!(qty.visible_errors(), vec!["server qty rejected".to_owned()]);
    qty.clear_error(Some(ErrorSource::Manual));
    assert_eq!(qty.visible_errors(), vec!["server qty rejected".to_owned()]);
    qty.clear_error(Some(ErrorSource::Server));
    assert!(qty.visible_errors().is_empty());

    // Unregister listener and confirm no further hits.
    form.unregister_field_listener(listener_id);
    qty.set_value(9);
    assert_eq!(*listener_hits.borrow(), 3);
}

#[test]
fn fm_fx_04_item_field_set_from_str_parse_matches_field_handle() {
    #[derive(Clone, Debug, Eq, PartialEq)]
    struct ParseErr(String);

    impl From<std::num::ParseIntError> for ParseErr {
        fn from(e: std::num::ParseIntError) -> Self {
            Self(e.to_string())
        }
    }

    let captured_form: Rc<RefCell<Option<FormHandle<ListFormModel, ParseErr>>>> =
        Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<ListFormModel, ParseErr>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = formoxus::use_form_with_error::<ListFormModel, ParseErr>(
            || ListFormModel {
                heading: "Order".to_owned(),
                rows: vec![RowModel {
                    title: "Widget".to_owned(),
                    qty: 3,
                }],
            },
            |_| {},
        );
        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div { "fm-fx-04-parse" } }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    let qty = form
        .collection(ListFormModel::fields().rows())
        .items()[0]
        .field(RowModel::fields().qty());

    assert!(qty.set_from_str_parse("not_a_num"));
    assert!(qty.has_parse_blocker());
    assert_eq!(qty.raw_draft_text().as_deref(), Some("not_a_num"));
    assert_eq!(qty.value(), Some(3));
    assert_eq!(qty.visible_errors().len(), 1);

    assert!(qty.set_from_str_parse("42"));
    assert!(!qty.has_parse_blocker());
    assert_eq!(qty.raw_draft_text().as_deref(), Some("42"));
    assert_eq!(qty.value(), Some(42));
    assert!(qty.visible_errors().is_empty());
}
