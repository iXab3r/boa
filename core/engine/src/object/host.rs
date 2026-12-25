//! Objects whose own properties belong to the embedder.
//!
//! An ordinary object stores its properties. A [`HostObject`] is asked for them: the embedder reads
//! and writes its own data when a script accesses a property. The object itself stores nothing, so
//! creating one is a single allocation however many properties it has.

use super::{
    JsData, JsObject, JsPrototype, NativeObject,
    internal_methods::{
        InternalMethodPropertyContext, InternalObjectMethods, ORDINARY_INTERNAL_METHODS,
        ordinary_define_own_property, ordinary_delete, ordinary_get_own_property,
        ordinary_own_property_keys, ordinary_prevent_extensions, ordinary_set,
        ordinary_set_prototype_of,
    },
    shape::{Shape, SharedShape, slot::SlotAttributes},
};
use crate::{
    Context, JsResult, JsValue,
    property::{DescriptorKind, PropertyDescriptor, PropertyKey},
};

/// What the host did with a request to change one of its properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostWrite {
    /// The host has no such property. The object handles the request like an ordinary object.
    NotOwn,
    /// The host made the change.
    Done,
    /// The host has the property and refuses the change. Strict code gets a `TypeError`; return an
    /// error instead to explain more.
    Refused,
}

/// Data whose object asks it for its own properties.
///
/// The methods receive the object, not the data, because they may run scripts. Release every borrow
/// of the data before calling into the context.
///
/// A property that the host does not have falls back to the ordinary behavior: a script may add
/// properties of its own, and the prototype chain works as usual.
///
/// # Examples
///
/// ```
/// use std::{cell::Cell, rc::Rc};
///
/// use boa_engine::{
///     Context, Finalize, JsData, JsObject, JsResult, JsValue, Source, Trace, js_string,
///     object::{HostObject, HostShape, HostWrite, InternalObjectMethods, host_methods},
///     property::{Attribute, PropertyDescriptor, PropertyKey},
/// };
///
/// #[derive(Trace, Finalize)]
/// struct Counter(#[unsafe_ignore_trace] Rc<Cell<i32>>);
///
/// impl JsData for Counter {
///     fn internal_methods(&self) -> &'static InternalObjectMethods {
///         host_methods::<Self>()
///     }
/// }
///
/// impl HostObject for Counter {
///     const FIXED_KEYS: bool = true;
///
///     fn own_property(
///         this: &JsObject,
///         key: &PropertyKey,
///         _: &mut Context,
///     ) -> JsResult<Option<PropertyDescriptor>> {
///         if *key != PropertyKey::from(js_string!("value")) {
///             return Ok(None);
///         }
///         let value = this.downcast_ref::<Self>().expect("a counter").0.get();
///         Ok(Some(
///             PropertyDescriptor::builder()
///                 .value(value)
///                 .writable(true)
///                 .enumerable(true)
///                 .configurable(true)
///                 .build(),
///         ))
///     }
///
///     fn set_own(
///         this: &JsObject,
///         key: &PropertyKey,
///         value: &JsValue,
///         context: &mut Context,
///     ) -> JsResult<HostWrite> {
///         if *key != PropertyKey::from(js_string!("value")) {
///             return Ok(HostWrite::NotOwn);
///         }
///         let value = value.to_i32(context)?;
///         this.downcast_ref::<Self>().expect("a counter").0.set(value);
///         Ok(HostWrite::Done)
///     }
///
///     fn own_keys(_: &JsObject, _: &mut Context) -> JsResult<Vec<PropertyKey>> {
///         Ok(vec![js_string!("value").into()])
///     }
/// }
///
/// # fn main() -> JsResult<()> {
/// let mut context = Context::default();
/// let count = Rc::new(Cell::new(1));
/// let prototype = context.intrinsics().constructors().object().prototype();
/// let counter = HostShape::new(Some(prototype)).create(Counter(Rc::clone(&count)));
/// context.register_global_property(js_string!("counter"), counter, Attribute::all())?;
/// context.eval(Source::from_bytes("counter.value += 41"))?;
/// assert_eq!(count.get(), 42);
/// # Ok(())
/// # }
/// ```
pub trait HostObject: NativeObject + JsData + Sized {
    /// Whether `Array.isArray` answers true. Such an object has a `length` and index properties.
    const IS_ARRAY: bool = false;

    /// Whether all objects of one [`HostShape`] have the same host properties forever. Then inline
    /// caches may keep what a lookup found outside the host, such as a prototype method.
    const FIXED_KEYS: bool = false;

    /// Describes a property of the host. Report it as configurable: the host may remove it.
    fn own_property(
        this: &JsObject,
        key: &PropertyKey,
        context: &mut Context,
    ) -> JsResult<Option<PropertyDescriptor>>;

    /// Reads a property. Override it to skip the descriptor, or to answer for keys that are not
    /// properties of the object, like the `get` trap of a proxy.
    fn own_value(
        this: &JsObject,
        key: &PropertyKey,
        receiver: &JsValue,
        context: &mut Context,
    ) -> JsResult<Option<JsValue>> {
        match Self::own_property(this, key, context)? {
            Some(property) => read(&property, receiver, context).map(Some),
            None => Ok(None),
        }
    }

    /// Whether the host has a property. Override it to skip the descriptor.
    fn has_own(this: &JsObject, key: &PropertyKey, context: &mut Context) -> JsResult<bool> {
        Ok(Self::own_property(this, key, context)?.is_some())
    }

    /// Writes a property by assignment to this object. The default makes the properties of the host
    /// read-only.
    fn set_own(
        this: &JsObject,
        key: &PropertyKey,
        value: &JsValue,
        context: &mut Context,
    ) -> JsResult<HostWrite> {
        let _ = value;
        refuse_own::<Self>(this, key, context)
    }

    /// Defines a property, for example by `Object.defineProperty` or `Object.freeze`.
    fn define_own(
        this: &JsObject,
        key: &PropertyKey,
        property: &PropertyDescriptor,
        context: &mut Context,
    ) -> JsResult<HostWrite> {
        let _ = property;
        refuse_own::<Self>(this, key, context)
    }

    /// Deletes a property.
    fn delete_own(
        this: &JsObject,
        key: &PropertyKey,
        context: &mut Context,
    ) -> JsResult<HostWrite> {
        refuse_own::<Self>(this, key, context)
    }

    /// A script is about to make the object non-extensible or to replace its prototype. A host that
    /// gives one object to several readers may stop doing so here.
    fn before_restriction(this: &JsObject, context: &mut Context) -> JsResult<()> {
        let _ = (this, context);
        Ok(())
    }

    /// All keys of the host in the order in which a script enumerates them.
    fn own_keys(this: &JsObject, context: &mut Context) -> JsResult<Vec<PropertyKey>>;
}

fn refuse_own<T: HostObject>(
    this: &JsObject,
    key: &PropertyKey,
    context: &mut Context,
) -> JsResult<HostWrite> {
    Ok(if T::has_own(this, key, context)? {
        HostWrite::Refused
    } else {
        HostWrite::NotOwn
    })
}

/// The internal methods of a [`HostObject`], to return from [`JsData::internal_methods`].
#[must_use]
pub const fn host_methods<T: HostObject>() -> &'static InternalObjectMethods {
    const {
        &InternalObjectMethods {
            is_host: true,
            is_host_array: T::IS_ARRAY,
            __set_prototype_of__: host_set_prototype_of::<T>,
            __prevent_extensions__: host_prevent_extensions::<T>,
            __get_own_property__: host_get_own_property::<T>,
            __define_own_property__: host_define_own_property::<T>,
            __has_property__: host_has_property::<T>,
            __get__: host_get::<T>,
            __try_get__: host_try_get::<T>,
            __set__: host_set::<T>,
            __delete__: host_delete::<T>,
            __own_property_keys__: host_own_property_keys::<T>,
            ..ORDINARY_INTERNAL_METHODS
        }
    }
}

/// What the objects of one host type share. Keep one per type and realm.
///
/// Inline caches recognize objects by their shape, so types with different host properties need
/// different shapes.
#[derive(Debug, Clone, crate::Trace, crate::Finalize)]
pub struct HostShape {
    shape: Shape,
}

impl HostShape {
    /// Creates a shape for objects with this prototype.
    #[must_use]
    pub fn new(prototype: JsPrototype) -> Self {
        // A root of its own: ordinary objects with this prototype must not share the shape.
        Self {
            shape: SharedShape::root()
                .change_prototype_transition(prototype)
                .into(),
        }
    }

    /// Creates an object around the data.
    pub fn create<T: HostObject>(&self, data: T) -> JsObject {
        JsObject::from_shape_and_data(self.shape.clone(), data)
    }
}

fn read(
    property: &PropertyDescriptor,
    receiver: &JsValue,
    context: &mut Context,
) -> JsResult<JsValue> {
    match property.kind() {
        DescriptorKind::Data {
            value: Some(value), ..
        } => Ok(value.clone()),
        DescriptorKind::Accessor { get: Some(get), .. } if !get.is_undefined() => {
            get.call(receiver, &[], context)
        }
        _ => Ok(JsValue::undefined()),
    }
}

fn forbid_caching(context: &mut InternalMethodPropertyContext<'_>) {
    context.slot().attributes |= SlotAttributes::NOT_CACHEABLE;
}

fn host_set_prototype_of<T: HostObject>(
    obj: &JsObject,
    prototype: JsPrototype,
    context: &mut Context,
) -> JsResult<bool> {
    T::before_restriction(obj, context)?;
    ordinary_set_prototype_of(obj, prototype, context)
}

fn host_prevent_extensions<T: HostObject>(obj: &JsObject, context: &mut Context) -> JsResult<bool> {
    T::before_restriction(obj, context)?;
    ordinary_prevent_extensions(obj, context)
}

fn host_get_own_property<T: HostObject>(
    obj: &JsObject,
    key: &PropertyKey,
    context: &mut InternalMethodPropertyContext<'_>,
) -> JsResult<Option<PropertyDescriptor>> {
    if let Some(property) = T::own_property(obj, key, context)? {
        forbid_caching(context);
        return Ok(Some(property.complete_property_descriptor()));
    }
    if !T::FIXED_KEYS {
        forbid_caching(context);
    }
    ordinary_get_own_property(obj, key, context)
}

fn host_define_own_property<T: HostObject>(
    obj: &JsObject,
    key: &PropertyKey,
    property: PropertyDescriptor,
    context: &mut InternalMethodPropertyContext<'_>,
) -> JsResult<bool> {
    forbid_caching(context);
    match T::define_own(obj, key, &property, context)? {
        HostWrite::NotOwn => ordinary_define_own_property(obj, key, property, context),
        done => Ok(done == HostWrite::Done),
    }
}

fn host_has_property<T: HostObject>(
    obj: &JsObject,
    key: &PropertyKey,
    context: &mut InternalMethodPropertyContext<'_>,
) -> JsResult<bool> {
    if T::has_own(obj, key, context)? || ordinary_get_own_property(obj, key, context)?.is_some() {
        return Ok(true);
    }
    match obj.prototype() {
        Some(parent) => parent.__has_property__(key, context),
        None => Ok(false),
    }
}

fn host_get<T: HostObject>(
    obj: &JsObject,
    key: &PropertyKey,
    receiver: JsValue,
    context: &mut InternalMethodPropertyContext<'_>,
) -> JsResult<JsValue> {
    host_try_get::<T>(obj, key, receiver, context).map(Option::unwrap_or_default)
}

fn host_try_get<T: HostObject>(
    obj: &JsObject,
    key: &PropertyKey,
    receiver: JsValue,
    context: &mut InternalMethodPropertyContext<'_>,
) -> JsResult<Option<JsValue>> {
    if let Some(value) = T::own_value(obj, key, &receiver, context)? {
        forbid_caching(context);
        return Ok(Some(value));
    }
    if !T::FIXED_KEYS {
        forbid_caching(context);
    }
    // The rest is `ordinary_try_get`, which would ask the host once more.
    if let Some(property) = ordinary_get_own_property(obj, key, context)? {
        return read(&property, &receiver, context).map(Some);
    }
    let Some(parent) = obj.prototype() else {
        return Ok(None);
    };
    context.slot().set_not_cacheable_if_already_prototype();
    context.slot().attributes |= SlotAttributes::PROTOTYPE;
    parent.__try_get__(key, receiver, context)
}

fn host_set<T: HostObject>(
    obj: &JsObject,
    key: PropertyKey,
    value: JsValue,
    receiver: JsValue,
    context: &mut InternalMethodPropertyContext<'_>,
) -> JsResult<bool> {
    // An object that inherits from this one gets a property of its own, as with ordinary objects.
    let is_receiver = receiver
        .as_object()
        .is_some_and(|receiver| JsObject::equals(&receiver, obj));
    let written = if is_receiver {
        T::set_own(obj, &key, &value, context)?
    } else {
        HostWrite::NotOwn
    };
    let result = match written {
        HostWrite::NotOwn => ordinary_set(obj, key, value, receiver, context),
        done => Ok(done == HostWrite::Done),
    };
    forbid_caching(context);
    result
}

fn host_delete<T: HostObject>(
    obj: &JsObject,
    key: &PropertyKey,
    context: &mut InternalMethodPropertyContext<'_>,
) -> JsResult<bool> {
    match T::delete_own(obj, key, context)? {
        HostWrite::NotOwn => ordinary_delete(obj, key, context),
        done => Ok(done == HostWrite::Done),
    }
}

fn host_own_property_keys<T: HostObject>(
    obj: &JsObject,
    context: &mut Context,
) -> JsResult<Vec<PropertyKey>> {
    let mut keys = T::own_keys(obj, context)?;
    for key in ordinary_own_property_keys(obj, context)? {
        // The host may have gained a key that a script had added before.
        if T::FIXED_KEYS || !T::has_own(obj, &key, context)? {
            keys.push(key);
        }
    }
    Ok(keys)
}
