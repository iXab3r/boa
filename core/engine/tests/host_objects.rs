//! Objects whose own properties belong to the embedder.

#![allow(unused_crate_dependencies)]
#![allow(missing_docs)]

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use boa_engine::{
    Context, Finalize, JsData, JsNativeError, JsObject, JsResult, JsString, JsValue, Source, Trace,
    js_string,
    object::{HostObject, HostShape, HostWrite, InternalObjectMethods, host_methods},
    property::{Attribute, PropertyDescriptor, PropertyKey},
};

fn data_property(value: impl Into<JsValue>) -> PropertyDescriptor {
    PropertyDescriptor::builder()
        .value(value.into())
        .writable(true)
        .enumerable(true)
        .configurable(true)
        .build()
}

fn is(key: &PropertyKey, name: &str) -> bool {
    *key == PropertyKey::from(JsString::from(name))
}

/// Two members, one of them writable. Counts the reads.
struct Life {
    hp: Cell<i32>,
    reads: Cell<u32>,
}

#[derive(Trace, Finalize)]
struct LifeHandle(#[unsafe_ignore_trace] Rc<Life>);

impl JsData for LifeHandle {
    fn internal_methods(&self) -> &'static InternalObjectMethods {
        host_methods::<Self>()
    }
}

impl HostObject for LifeHandle {
    const FIXED_KEYS: bool = true;

    fn own_property(
        this: &JsObject,
        key: &PropertyKey,
        _: &mut Context,
    ) -> JsResult<Option<PropertyDescriptor>> {
        let life = Rc::clone(&this.downcast_ref::<Self>().unwrap().0);
        Ok(if is(key, "hp") {
            life.reads.set(life.reads.get() + 1);
            Some(data_property(life.hp.get()))
        } else if is(key, "max") {
            Some(data_property(100))
        } else {
            None
        })
    }

    fn has_own(_: &JsObject, key: &PropertyKey, _: &mut Context) -> JsResult<bool> {
        Ok(is(key, "hp") || is(key, "max"))
    }

    fn set_own(
        this: &JsObject,
        key: &PropertyKey,
        value: &JsValue,
        context: &mut Context,
    ) -> JsResult<HostWrite> {
        if is(key, "hp") {
            let value = value.to_i32(context)?;
            this.downcast_ref::<Self>().unwrap().0.hp.set(value);
            return Ok(HostWrite::Done);
        }
        if is(key, "max") {
            return Err(JsNativeError::typ().with_message("max is read-only").into());
        }
        Ok(HostWrite::NotOwn)
    }

    fn own_keys(_: &JsObject, _: &mut Context) -> JsResult<Vec<PropertyKey>> {
        Ok(vec![js_string!("hp").into(), js_string!("max").into()])
    }
}

/// A list with changing contents.
#[derive(Trace, Finalize)]
struct Numbers(#[unsafe_ignore_trace] Rc<RefCell<Vec<i32>>>);

impl JsData for Numbers {
    fn internal_methods(&self) -> &'static InternalObjectMethods {
        host_methods::<Self>()
    }
}

impl HostObject for Numbers {
    const IS_ARRAY: bool = true;

    fn own_property(
        this: &JsObject,
        key: &PropertyKey,
        _: &mut Context,
    ) -> JsResult<Option<PropertyDescriptor>> {
        let items = Rc::clone(&this.downcast_ref::<Self>().unwrap().0);
        let items = items.borrow();
        Ok(match key {
            PropertyKey::Index(index) => {
                items.get(index.get() as usize).copied().map(data_property)
            }
            key if is(key, "length") => Some(data_property(items.len())),
            _ => None,
        })
    }

    fn own_keys(this: &JsObject, _: &mut Context) -> JsResult<Vec<PropertyKey>> {
        let count = this.downcast_ref::<Self>().unwrap().0.borrow().len();
        Ok((0..count).map(PropertyKey::from).collect())
    }
}

/// A dictionary that may gain any key.
#[derive(Trace, Finalize)]
struct Names(#[unsafe_ignore_trace] Rc<RefCell<Vec<(String, i32)>>>);

impl JsData for Names {
    fn internal_methods(&self) -> &'static InternalObjectMethods {
        host_methods::<Self>()
    }
}

impl HostObject for Names {
    fn own_property(
        this: &JsObject,
        key: &PropertyKey,
        _: &mut Context,
    ) -> JsResult<Option<PropertyDescriptor>> {
        let names = Rc::clone(&this.downcast_ref::<Self>().unwrap().0);
        let found = names
            .borrow()
            .iter()
            .find(|name| is(key, &name.0))
            .map(|name| name.1);
        Ok(found.map(data_property))
    }

    fn own_keys(this: &JsObject, _: &mut Context) -> JsResult<Vec<PropertyKey>> {
        let names = Rc::clone(&this.downcast_ref::<Self>().unwrap().0);
        let keys = names
            .borrow()
            .iter()
            .map(|name| JsString::from(name.0.as_str()).into())
            .collect();
        Ok(keys)
    }
}

struct Scene {
    context: Context,
    life: Rc<Life>,
    numbers: Rc<RefCell<Vec<i32>>>,
    names: Rc<RefCell<Vec<(String, i32)>>>,
}

impl Scene {
    fn new() -> Self {
        let mut context = Context::default();
        let life = Rc::new(Life {
            hp: Cell::new(70),
            reads: Cell::new(0),
        });
        let numbers = Rc::new(RefCell::new(vec![3, 1, 2]));
        let names = Rc::new(RefCell::new(vec![("b".to_owned(), 2), ("a".to_owned(), 1)]));
        let constructors = context.intrinsics().constructors();
        let object = constructors.object().prototype();
        let array = constructors.array().prototype();
        for (name, value) in [
            (
                "life",
                HostShape::new(Some(object.clone())).create(LifeHandle(Rc::clone(&life))),
            ),
            (
                "numbers",
                HostShape::new(Some(array)).create(Numbers(Rc::clone(&numbers))),
            ),
            (
                "names",
                HostShape::new(Some(object)).create(Names(Rc::clone(&names))),
            ),
        ] {
            context
                .register_global_property(JsString::from(name), value, Attribute::all())
                .unwrap();
        }
        Self {
            context,
            life,
            numbers,
            names,
        }
    }

    #[track_caller]
    fn check(&mut self, source: &str, expected: &str) {
        let result = match self.context.eval(Source::from_bytes(source)) {
            Ok(value) => value
                .to_string(&mut self.context)
                .unwrap()
                .to_std_string_escaped(),
            // Drop the position in the source.
            Err(error) => error
                .to_string()
                .split(" (")
                .next()
                .unwrap_or_default()
                .to_owned(),
        };
        assert_eq!(result, expected, "{source}");
    }
}

#[test]
fn a_script_reads_and_writes_the_data_of_the_host() {
    let mut scene = Scene::new();
    scene.check("life.hp", "70");
    scene.life.hp.set(5);
    scene.check("life.hp", "5");
    scene.check("life.hp = 40; life.hp += 2; life.hp", "42");
    assert_eq!(scene.life.hp.get(), 42);
    scene.check("life.max = 1", "TypeError: max is read-only");
    scene.check("life.max", "100");
}

#[test]
fn enumeration_shows_the_properties_of_the_host() {
    let mut scene = Scene::new();
    scene.check("JSON.stringify(life)", r#"{"hp":70,"max":100}"#);
    scene.check(
        "JSON.stringify({ ...life, hp: 1 })",
        r#"{"hp":1,"max":100}"#,
    );
    scene.check("Object.entries(names).join('|')", "b,2|a,1");
    scene.check(
        "let keys = ''; for (const key in life) keys += key + ';'; keys",
        "hp;max;",
    );
    scene.check(
        "'hp' in life && !('mp' in life) && Object.hasOwn(life, 'hp')",
        "true",
    );
}

#[test]
fn the_host_keeps_its_properties() {
    let mut scene = Scene::new();
    scene.check(
        "'use strict'; delete life.hp",
        "TypeError: Cannot delete property",
    );
    scene.check(
        "Reflect.deleteProperty(life, 'hp') || Reflect.defineProperty(life, 'hp', { value: 1 })",
        "false",
    );
    scene.check(
        "try { Object.freeze(life); 'frozen' } catch (error) { error.name }",
        "TypeError",
    );
    scene.check("life.hp", "70");
}

#[test]
fn a_script_may_add_properties_of_its_own() {
    let mut scene = Scene::new();
    scene.check(
        "life.note = 'x'; life.note + Object.keys(life)",
        "xhp,max,note",
    );
    scene.check("delete life.note; life.note", "undefined");
    scene.check("Object.create(life).hp", "70");
    // An heir does not write into its prototype.
    scene.check(
        "const heir = Object.create(life); heir.hp = 1; heir.hp + ',' + life.hp",
        "1,70",
    );
}

#[test]
fn a_list_of_the_host_is_an_array() {
    let mut scene = Scene::new();
    scene.check("Array.isArray(numbers) && numbers instanceof Array", "true");
    scene.check(
        "numbers.length + ':' + [...numbers] + ':' + numbers.map(x => x * 2)",
        "3:3,1,2:6,2,4",
    );
    scene.check("[0].concat(numbers).toSorted().join()", "0,1,2,3");
    scene.check("JSON.stringify({ numbers })", r#"{"numbers":[3,1,2]}"#);
    scene.numbers.borrow_mut().push(9);
    scene.check(
        "numbers.length + ':' + numbers.at(-1) + ':' + numbers[4]",
        "4:9:undefined",
    );
}

/// One expression sees several kinds of objects with the same prototype.
#[test]
fn inline_caches_do_not_mix_host_objects_with_others() {
    let mut scene = Scene::new();
    scene.names.borrow_mut().push(("valueOf".to_owned(), 7));
    scene.check(
        "function kind(object) { return typeof object.valueOf; }
         const plain = {}; let seen = '';
         for (const object of [plain, plain, life, life, names, names, plain]) seen += kind(object)[0];
         seen",
        "ffffnnf",
    );
    scene.check(
        "function late(object) { return typeof object.toString; } late(names) + late(names)",
        "functionfunction",
    );
    scene.names.borrow_mut().push(("toString".to_owned(), 1));
    scene.check("late(names)", "number");
}

#[test]
fn conversion_to_json_reads_the_host() {
    let mut scene = Scene::new();
    let value = scene
        .context
        .eval(Source::from_bytes("({ life, numbers, rows: [names] })"))
        .unwrap();
    assert_eq!(
        value
            .to_json(&mut scene.context)
            .unwrap()
            .unwrap()
            .to_string(),
        r#"{"life":{"hp":70,"max":100},"numbers":[3,1,2],"rows":[{"a":1,"b":2}]}"#
    );
}

#[test]
fn listing_keys_does_not_read_a_member_twice() {
    let mut scene = Scene::new();
    scene.check("life.hp + life.hp", "140");
    assert_eq!(scene.life.reads.get(), 2);
}
