//! `FM-FX-01`: `RefCell` Re-Entrancy Safety tests.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use dioxus::core::{ReactiveContext, ScopeId, VirtualDom};
use dioxus::prelude::*;
use formoxus::{FieldHandle, FormHandle, FormModel, use_field_listener, use_form};

use crate::support::{TwoFieldModel, render_now};

#[test]
fn fm_fx_01_cross_field_listener_writes_without_borrow_error() {
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));
    let b_renders = Rc::new(RefCell::new(0usize));
    let last_b_rendered = Rc::new(RefCell::new(String::new()));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
        b_renders: Rc<RefCell<usize>>,
        last_b_rendered: Rc<RefCell<String>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    #[derive(Props, Clone)]
    struct FieldBReaderProps {
        field_b: FieldHandle<TwoFieldModel, String>,
        b_renders: Rc<RefCell<usize>>,
        last_b_rendered: Rc<RefCell<String>>,
    }
    impl PartialEq for FieldBReaderProps {
        fn eq(&self, other: &Self) -> bool {
            self.field_b == other.field_b
        }
    }

    fn field_b_reader(props: FieldBReaderProps) -> Element {
        *props.b_renders.borrow_mut() += 1;
        let val = props.field_b.value();
        *props.last_b_rendered.borrow_mut() = val.clone();
        rsx! { span { "{val}" } }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form(TwoFieldModel::default);
        let fields = TwoFieldModel::fields();
        let field_a = form.field(fields.a());
        let field_b = form.field(fields.b());

        use_field_listener(field_a, move || {
            let a_val = field_a.peek_value().unwrap_or_default();
            form.set_value(&TwoFieldModel::fields().b(), format!("mirror:{a_val}"));
        });

        *props.captured_form.borrow_mut() = Some(form);

        rsx! {
            field_b_reader {
                field_b,
                b_renders: Rc::clone(&props.b_renders),
                last_b_rendered: Rc::clone(&props.last_b_rendered),
            }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
            b_renders: Rc::clone(&b_renders),
            last_b_rendered: Rc::clone(&last_b_rendered),
        },
    );
    dom.rebuild_in_place();
    assert_eq!(*b_renders.borrow(), 1);

    let form = captured_form.borrow().expect("form mounted");
    form.set_value(&TwoFieldModel::fields().a(), "hello".to_owned());
    render_now(&mut dom);

    assert_eq!(form.field(TwoFieldModel::fields().a()).value(), "hello");
    assert_eq!(form.field(TwoFieldModel::fields().b()).value(), "mirror:hello");
    assert_eq!(*last_b_rendered.borrow(), "mirror:hello");
    assert_eq!(*b_renders.borrow(), 2);
}

#[test]
#[should_panic(expected = "formoxus re-entrancy violation")]
fn fm_fx_01_self_reentrant_listener_panics_with_explicit_diagnostic() {
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form(TwoFieldModel::default);
        let field_a = form.field(TwoFieldModel::fields().a());

        use_field_listener(field_a, move || {
            let cur = field_a.peek_value().unwrap_or_default();
            field_a.set_value(format!("{cur}!"));
        });

        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div {} }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    form.set_value(&TwoFieldModel::fields().a(), "loop".to_owned());
}

#[test]
#[should_panic(expected = "formoxus re-entrancy violation")]
fn fm_fx_01_cyclic_cross_field_listeners_panic_with_explicit_diagnostic() {
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form(TwoFieldModel::default);
        let field_a = form.field(TwoFieldModel::fields().a());
        let field_b = form.field(TwoFieldModel::fields().b());

        use_field_listener(field_a, move || {
            field_b.set_value("from_a".to_owned());
        });
        use_field_listener(field_b, move || {
            field_a.set_value("from_b".to_owned());
        });

        *props.captured_form.borrow_mut() = Some(form);
        rsx! { div {} }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
        },
    );
    dom.rebuild_in_place();

    let form = captured_form.borrow().expect("form mounted");
    form.set_value(&TwoFieldModel::fields().a(), "start".to_owned());
}

#[test]
fn fm_fx_01_custom_reactive_context_reads_field_value_during_notify() {
    let captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>> =
        Rc::new(RefCell::new(None));
    let observed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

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
        let form = use_form(|| TwoFieldModel {
            a: "init".to_owned(),
            ..Default::default()
        });
        let field_a = form.field(TwoFieldModel::fields().a());
        *props.captured_field.borrow_mut() = Some(field_a);
        rsx! { div {} }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_field: Rc::clone(&captured_field),
        },
    );
    dom.rebuild_in_place();

    let field_a = captured_field.borrow().expect("field mounted");
    let observed_in_cb = Arc::clone(&observed);

    // Build a custom ReactiveContext whose notification callback synchronously reads
    // `field_a.value()` AND `ReadableExt::read(&field_a)` during Phase 3 fanout.
    // Must succeed with zero `BorrowMutError` because Phase 1/3 dropped all RefCell guards.
    thread_local! {
        static TEST_FIELD: RefCell<Option<FieldHandle<TwoFieldModel, String>>> = const { RefCell::new(None) };
    }
    TEST_FIELD.with(|slot| *slot.borrow_mut() = Some(field_a));

    let ctx = dom.in_runtime(|| {
        ReactiveContext::new_with_callback(
            move || {
                TEST_FIELD.with(|slot| {
                    let field = slot.borrow().expect("field stored");
                    let val_via_method = field.value();
                    let val_via_readable = field.read().clone();
                    assert_eq!(val_via_method, val_via_readable);
                    observed_in_cb.lock().expect("lock").push(val_via_method);
                });
            },
            ScopeId::ROOT,
            std::panic::Location::caller(),
        )
    });

    // Subscribe `ctx` to `field_a`.
    let initial = ctx.run_in(|| field_a.value());
    assert_eq!(initial, "init");

    // Mutate `field_a`: Phase 3 calls `ctx.mark_dirty()`, which synchronously reads `field_a`.
    field_a.set_value("after_one".to_owned());
    field_a.set_value("after_two".to_owned());

    TEST_FIELD.with(|slot| *slot.borrow_mut() = None);

    assert_eq!(
        *observed.lock().expect("lock"),
        vec!["after_one".to_owned(), "after_two".to_owned()]
    );
}
