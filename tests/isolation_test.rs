//! `FM-FX-02`: Fine-Grained Selector Isolation & Cached `ReadSignal` tests.

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::core::{SuperInto, VirtualDom};
use dioxus::prelude::*;
use formoxus::{
    CollectionHandle, CollectionItemHandle, FieldHandle, FormHandle, FormModel, use_form,
};

use crate::support::{ListFormModel, RowModel, TwoFieldModel, render_now};

#[test]
fn fm_fx_02_sibling_field_isolation_across_five_edits() {
    let captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>> = Rc::new(RefCell::new(None));
    let a_renders = Rc::new(RefCell::new(0usize));
    let b_renders = Rc::new(RefCell::new(0usize));

    #[derive(Props, Clone)]
    struct SiblingProps {
        field: FieldHandle<TwoFieldModel, String>,
        renders: Rc<RefCell<usize>>,
    }
    impl PartialEq for SiblingProps {
        fn eq(&self, other: &Self) -> bool {
            self.field == other.field
        }
    }

    fn field_view(props: SiblingProps) -> Element {
        *props.renders.borrow_mut() += 1;
        let val = props.field.value();
        let errs = props.field.visible_errors();
        let err_count = errs.len();
        rsx! { div { "{val}:{err_count}" } }
    }

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<TwoFieldModel>>>>,
        a_renders: Rc<RefCell<usize>>,
        b_renders: Rc<RefCell<usize>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form(TwoFieldModel::default);
        let fields = TwoFieldModel::fields();
        let field_a = form.field(fields.a());
        let field_b = form.field(fields.b());
        *props.captured_form.borrow_mut() = Some(form);

        rsx! {
            field_view { field: field_a, renders: Rc::clone(&props.a_renders) }
            field_view { field: field_b, renders: Rc::clone(&props.b_renders) }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
            a_renders: Rc::clone(&a_renders),
            b_renders: Rc::clone(&b_renders),
        },
    );
    dom.rebuild_in_place();
    assert_eq!(*a_renders.borrow(), 1);
    assert_eq!(*b_renders.borrow(), 1);

    let form = captured_form.borrow().expect("form mounted");
    let field_a = form.field(TwoFieldModel::fields().a());

    for i in 1..=5 {
        field_a.set_value(format!("edit-{i}"));
        render_now(&mut dom);
    }

    assert_eq!(*a_renders.borrow(), 6);
    assert_eq!(
        *b_renders.borrow(),
        1,
        "sibling component reading field B must stay at render count 1 across 5 edits to A"
    );

    // Setting an error on field A must also leave sibling B untouched.
    field_a.set_error("bad a".to_owned());
    render_now(&mut dom);
    assert_eq!(*a_renders.borrow(), 7);
    assert_eq!(*b_renders.borrow(), 1);
}

#[test]
fn fm_fx_02_collection_append_leaves_untouched_row_render_count_one() {
    let captured_col: Rc<RefCell<Option<CollectionHandle<ListFormModel, RowModel>>>> =
        Rc::new(RefCell::new(None));
    let row0_renders = Rc::new(RefCell::new(0usize));

    #[derive(Props, Clone)]
    struct RowTitleViewProps {
        item: CollectionItemHandle<ListFormModel, RowModel>,
        is_row0: bool,
        row0_renders: Rc<RefCell<usize>>,
    }
    impl PartialEq for RowTitleViewProps {
        fn eq(&self, other: &Self) -> bool {
            self.item == other.item && self.is_row0 == other.is_row0
        }
    }

    fn row_title_view(props: RowTitleViewProps) -> Element {
        if props.is_row0 {
            *props.row0_renders.borrow_mut() += 1;
        }
        let title_field = props.item.field(RowModel::fields().title());
        let title = title_field.value().unwrap_or_default();
        rsx! { span { "{title}" } }
    }

    #[derive(Props, Clone)]
    struct AppProps {
        captured_col: Rc<RefCell<Option<CollectionHandle<ListFormModel, RowModel>>>>,
        row0_renders: Rc<RefCell<usize>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form(|| ListFormModel {
            heading: "Orders".to_owned(),
            rows: vec![RowModel {
                title: "Initial Row".to_owned(),
                qty: 1,
            }],
        });
        let rows_col = form.collection(ListFormModel::fields().rows());
        *props.captured_col.borrow_mut() = Some(rows_col);

        let items = rows_col.items();
        let first_id = items.first().map(|it| it.id());
        rsx! {
            ul {
                for item in items {
                    li { key: "{item.id()}",
                        row_title_view {
                            item,
                            is_row0: Some(item.id()) == first_id,
                            row0_renders: Rc::clone(&props.row0_renders),
                        }
                    }
                }
            }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_col: Rc::clone(&captured_col),
            row0_renders: Rc::clone(&row0_renders),
        },
    );
    dom.rebuild_in_place();
    assert_eq!(*row0_renders.borrow(), 1);

    let col = captured_col.borrow().expect("collection mounted");
    for i in 1..=3 {
        col.append(RowModel {
            title: format!("Appended {i}"),
            qty: i,
        });
        render_now(&mut dom);
    }

    assert_eq!(col.len(), 4);
    assert_eq!(
        *row0_renders.borrow(),
        1,
        "untouched row 0 field component must stay at render count 1 after appends"
    );
}

#[test]
fn fm_fx_02_removing_last_row_wakes_surviving_row_reading_is_last_and_index() {
    let captured_col: Rc<RefCell<Option<CollectionHandle<ListFormModel, RowModel>>>> =
        Rc::new(RefCell::new(None));
    let row0_state: Rc<RefCell<Vec<(Option<usize>, bool, bool)>>> = Rc::new(RefCell::new(Vec::new()));

    #[derive(Props, Clone)]
    struct RowPositionViewProps {
        item: CollectionItemHandle<ListFormModel, RowModel>,
        track: bool,
        row0_state: Rc<RefCell<Vec<(Option<usize>, bool, bool)>>>,
    }
    impl PartialEq for RowPositionViewProps {
        fn eq(&self, other: &Self) -> bool {
            self.item == other.item && self.track == other.track
        }
    }

    fn row_position_view(props: RowPositionViewProps) -> Element {
        let idx = props.item.index();
        let first = props.item.is_first();
        let last = props.item.is_last();
        if props.track {
            props.row0_state.borrow_mut().push((idx, first, last));
        }
        rsx! { span { "{idx:?}:{first}:{last}" } }
    }

    #[derive(Props, Clone)]
    struct AppProps {
        captured_col: Rc<RefCell<Option<CollectionHandle<ListFormModel, RowModel>>>>,
        row0_state: Rc<RefCell<Vec<(Option<usize>, bool, bool)>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form(|| ListFormModel {
            heading: "Steps".to_owned(),
            rows: vec![
                RowModel {
                    title: "Row A".to_owned(),
                    qty: 1,
                },
                RowModel {
                    title: "Row B".to_owned(),
                    qty: 2,
                },
            ],
        });
        let rows_col = form.collection(ListFormModel::fields().rows());
        *props.captured_col.borrow_mut() = Some(rows_col);

        let items = rows_col.items();
        let tracked_id = use_hook(|| items[0].id());
        rsx! {
            ul {
                for item in items {
                    li { key: "{item.id()}",
                        row_position_view {
                            item,
                            track: item.id() == tracked_id,
                            row0_state: Rc::clone(&props.row0_state),
                        }
                    }
                }
            }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_col: Rc::clone(&captured_col),
            row0_state: Rc::clone(&row0_state),
        },
    );
    dom.rebuild_in_place();
    assert_eq!(*row0_state.borrow(), vec![(Some(0), true, false)]);

    let col = captured_col.borrow().expect("collection mounted");
    let ids = col.item_ids();
    assert_eq!(ids.len(), 2);

    // Remove the last row (Row B); surviving Row A has identical `Copy + PartialEq` props,
    // yet MUST wake because `index()` / `is_last()` subscribed to `CollectionStructure`.
    let removed = col.remove(ids[1]);
    assert!(removed.is_some());
    render_now(&mut dom);

    assert_eq!(
        *row0_state.borrow(),
        vec![(Some(0), true, false), (Some(0), true, true)]
    );

    // Insert a new item at index 0; Row A shifts from index 0 to index 1 and `is_first` flips!
    col.insert(
        0,
        RowModel {
            title: "Row Prepended".to_owned(),
            qty: 9,
        },
    );
    render_now(&mut dom);

    assert_eq!(
        *row0_state.borrow(),
        vec![
            (Some(0), true, false),
            (Some(0), true, true),
            (Some(1), false, true),
        ]
    );
}

#[test]
fn fm_fx_02_cached_super_into_read_signal_equality_and_reactivity() {
    let observed_signals: Rc<RefCell<Vec<ReadSignal<String>>>> = Rc::new(RefCell::new(Vec::new()));
    let child_seen_values: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let bump_parent: Rc<RefCell<Option<Signal<u32>>>> = Rc::new(RefCell::new(None));
    let captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>> =
        Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct ChildReaderProps {
        value: ReadSignal<String>,
        child_seen_values: Rc<RefCell<Vec<String>>>,
    }
    impl PartialEq for ChildReaderProps {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    fn child_reader(props: ChildReaderProps) -> Element {
        let current = props.value.cloned();
        props.child_seen_values.borrow_mut().push(current.clone());
        rsx! { span { "{current}" } }
    }

    #[derive(Props, Clone)]
    struct AppProps {
        observed_signals: Rc<RefCell<Vec<ReadSignal<String>>>>,
        child_seen_values: Rc<RefCell<Vec<String>>>,
        bump_parent: Rc<RefCell<Option<Signal<u32>>>>,
        captured_field: Rc<RefCell<Option<FieldHandle<TwoFieldModel, String>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let tick = use_signal(|| 0u32);
        let _read_tick = tick();
        *props.bump_parent.borrow_mut() = Some(tick);

        let form = use_form(|| TwoFieldModel {
            a: "alpha".to_owned(),
            ..Default::default()
        });
        let field_a = form.field(TwoFieldModel::fields().a());
        *props.captured_field.borrow_mut() = Some(field_a);

        // Convert via `SuperInto<ReadSignal<String>>` on every parent render.
        let rs: ReadSignal<String> = field_a.super_into();
        props.observed_signals.borrow_mut().push(rs);

        rsx! {
            child_reader {
                value: rs,
                child_seen_values: Rc::clone(&props.child_seen_values),
            }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            observed_signals: Rc::clone(&observed_signals),
            child_seen_values: Rc::clone(&child_seen_values),
            bump_parent: Rc::clone(&bump_parent),
            captured_field: Rc::clone(&captured_field),
        },
    );
    dom.rebuild_in_place();

    // Force 4 parent re-renders without mutating `field_a`.
    let mut tick = bump_parent.borrow().expect("tick signal");
    for n in 1..=4 {
        tick.set(n);
        render_now(&mut dom);
    }

    let sigs = observed_signals.borrow();
    assert_eq!(sigs.len(), 5);
    for rs in sigs.iter() {
        assert_eq!(
            *rs, sigs[0],
            "cached ReadSignal must compare PartialEq across all renders"
        );
    }
    // Because `ReadSignal` stayed PartialEq, `child_reader` was memoized and rendered only ONCE!
    assert_eq!(*child_seen_values.borrow(), vec!["alpha".to_owned()]);

    // Now mutate `field_a` — `child_reader` subscribes through the cached `ReadSignal` and updates!
    let field_a = captured_field.borrow().expect("field mounted");
    field_a.set_value("beta".to_owned());
    render_now(&mut dom);
    assert_eq!(
        *child_seen_values.borrow(),
        vec!["alpha".to_owned(), "beta".to_owned()]
    );
}

#[test]
fn fm_fx_02_deduplicated_field_handles_and_nested_collections() {
    #[derive(formoxus::Form, Clone, Debug, Default, PartialEq)]
    struct Tag {
        label: String,
    }

    #[derive(formoxus::Form, Clone, Debug, Default, PartialEq)]
    struct Group {
        name: String,
        tags: Vec<Tag>,
    }

    #[derive(formoxus::Form, Clone, Debug, Default, PartialEq)]
    struct NestedForm {
        groups: Vec<Group>,
        note: Option<String>,
    }

    static EMPTY_NOTE: String = String::new();
    let captured_form: Rc<RefCell<Option<FormHandle<NestedForm>>>> = Rc::new(RefCell::new(None));

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<NestedForm>>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form(|| NestedForm {
            groups: vec![Group {
                name: "Primary".to_owned(),
                tags: vec![Tag {
                    label: "rust".to_owned(),
                }],
            }],
            note: None,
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

    // Repeated `.or(&STATIC)` paths deduplicate to PartialEq-equal FieldHandles & ReadSignals.
    let note1 = form.field(NestedForm::fields().note().or(&EMPTY_NOTE));
    let note2 = form.field(NestedForm::fields().note().or(&EMPTY_NOTE));
    assert_eq!(note1, note2);
    assert_eq!(note1.read_signal(), note2.read_signal());

    // Arbitrary nested collections work via `CollectionItemHandle::nested_collection`.
    let groups = form.collection(NestedForm::fields().groups());
    let group0 = groups.items()[0];
    let tags = group0.nested_collection(Group::fields().tags());
    assert_eq!(tags.len(), 1);
    let tag0_label = tags.items()[0].field(Tag::fields().label());
    assert_eq!(tag0_label.value().as_deref(), Some("rust"));

    assert!(tag0_label.set_value("dioxus".to_owned()));
    assert_eq!(tag0_label.value().as_deref(), Some("dioxus"));
    assert_eq!(tag0_label.live_name().as_deref(), Some("groups[0].tags[0].label"));
}

#[test]
fn fm_fx_02_parent_struct_overwrite_syncs_and_wakes_child_even_with_draft_or_error_flags() {
    #[derive(formoxus::Form, Clone, Debug, Default, PartialEq)]
    struct Address {
        city: String,
        zip: u32,
    }

    #[derive(formoxus::Form, Clone, Debug, Default, PartialEq)]
    struct Profile {
        address: Address,
    }

    let captured_form: Rc<RefCell<Option<FormHandle<Profile>>>> = Rc::new(RefCell::new(None));
    let zip_renders = Rc::new(RefCell::new(0usize));
    let zip_seen_values: Rc<RefCell<Vec<(u32, u32)>>> = Rc::new(RefCell::new(Vec::new()));

    #[derive(Props, Clone)]
    struct ZipReaderProps {
        zip_field: FieldHandle<Profile, u32>,
        zip_signal: ReadSignal<u32>,
        zip_renders: Rc<RefCell<usize>>,
        zip_seen_values: Rc<RefCell<Vec<(u32, u32)>>>,
    }
    impl PartialEq for ZipReaderProps {
        fn eq(&self, other: &Self) -> bool {
            self.zip_field == other.zip_field && self.zip_signal == other.zip_signal
        }
    }

    fn zip_reader(props: ZipReaderProps) -> Element {
        *props.zip_renders.borrow_mut() += 1;
        let from_field = props.zip_field.value();
        let from_signal = props.zip_signal.cloned();
        props
            .zip_seen_values
            .borrow_mut()
            .push((from_field, from_signal));
        rsx! { span { "{from_field}:{from_signal}" } }
    }

    #[derive(Props, Clone)]
    struct AppProps {
        captured_form: Rc<RefCell<Option<FormHandle<Profile>>>>,
        zip_renders: Rc<RefCell<usize>>,
        zip_seen_values: Rc<RefCell<Vec<(u32, u32)>>>,
    }
    impl PartialEq for AppProps {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }

    fn app(props: AppProps) -> Element {
        let form = use_form(|| Profile {
            address: Address {
                city: "Busan".to_owned(),
                zip: 10001,
            },
        });
        let zip_path = Profile::fields().address().join(Address::fields().zip());
        let zip_field = form.field(zip_path);
        let zip_signal: ReadSignal<u32> = zip_field.super_into();
        *props.captured_form.borrow_mut() = Some(form);

        rsx! {
            zip_reader {
                zip_field,
                zip_signal,
                zip_renders: Rc::clone(&props.zip_renders),
                zip_seen_values: Rc::clone(&props.zip_seen_values),
            }
        }
    }

    let mut dom = VirtualDom::new_with_props(
        app,
        AppProps {
            captured_form: Rc::clone(&captured_form),
            zip_renders: Rc::clone(&zip_renders),
            zip_seen_values: Rc::clone(&zip_seen_values),
        },
    );
    dom.rebuild_in_place();
    assert_eq!(*zip_renders.borrow(), 1);
    assert_eq!(*zip_seen_values.borrow(), vec![(10001, 10001)]);

    let form = captured_form.borrow().expect("form mounted");
    let city_path = Profile::fields().address().join(Address::fields().city());
    let zip_path = Profile::fields().address().join(Address::fields().zip());
    let zip_field = form.field(zip_path.clone());

    // 1. Editing sibling `address.city` marks `address` as an ancestor VALUE and `address.city`
    //    as VALUE, so `zip_reader` MUST remain isolated (render count == 1).
    form.set_value(&city_path, "Incheon".to_owned());
    render_now(&mut dom);
    assert_eq!(*zip_renders.borrow(), 1);

    // 2. Attach a raw draft parse blocker on `address.zip`. Overwriting the parent `address`
    //    struct now emits BOTH `address: VALUE | META` AND `address.zip: DRAFT | ERRORS`
    //    (non-VALUE flags on descendant). Child `FieldSlot::cached_value` (`ReadSignal`) and
    //    child `VALUE` subscribers MUST still sync and wake!
    zip_field.set_from_str("not_zip", |raw| {
        raw.parse::<u32>().map_err(|_| "bad zip".to_owned())
    });
    render_now(&mut dom);
    assert_eq!(*zip_renders.borrow(), 1);

    form.set_value(
        &Profile::fields().address(),
        Address {
            city: "Seoul".to_owned(),
            zip: 90210,
        },
    );
    render_now(&mut dom);

    assert_eq!(*zip_renders.borrow(), 2);
    assert_eq!(zip_field.value(), 90210);
    assert_eq!(zip_field.read_signal().cloned(), 90210);
    assert_eq!(
        *zip_seen_values.borrow(),
        vec![(10001, 10001), (90210, 90210)]
    );
}
