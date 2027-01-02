//! A container for those extra data could be carried on request or notification.
//!
//! This file is copied and modified from crate [http](https://github.com/hyperium/http).
//!
//! - Original code license: <https://github.com/hyperium/http/blob/master/LICENSE-MIT>
//! - Original code: <https://github.com/hyperium/http/blob/master/src/extensions.rs>
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    fmt,
    hash::{BuildHasherDefault, Hasher},
};

type AnyMap = HashMap<TypeId, Box<dyn AnyClone + Send + Sync>, BuildHasherDefault<IdHasher>>;

// With TypeIds as keys, there's no need to hash them. They are already hashes
// themselves, coming from the compiler. The IdHasher just holds the u64 of
// the TypeId, and then returns it, instead of doing any bit fiddling.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, _: &[u8]) {
        unreachable!("TypeId calls write_u64 or write_u128");
    }

    #[inline]
    fn write_u64(&mut self, id: u64) {
        self.0 = id;
    }

    #[inline]
    fn write_u128(&mut self, id: u128) {
        self.0 = (id as u64) ^ ((id >> 64) as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

type BoxedExt = Box<dyn AnyClone + Send + Sync>;

const SMALL_CAP: usize = 4;

type SmallSlots = [Option<(TypeId, BoxedExt)>; SMALL_CAP];

enum ExtensionsInner {
    Empty,
    One(TypeId, BoxedExt),
    Small(Box<SmallSlots>),
    Many(Box<AnyMap>),
}

impl Clone for ExtensionsInner {
    fn clone(&self) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::One(tid, val) => Self::One(*tid, val.clone()),
            Self::Small(slots) => Self::Small(Box::new(std::array::from_fn(|i| {
                slots[i].as_ref().map(|(k, v)| (*k, v.clone()))
            }))),
            Self::Many(map) => Self::Many(map.clone()),
        }
    }
}

/// A type map of protocol extensions.
///
/// `Extensions` can be used by `Request` `Notification` and `Response` to store
/// extra data derived from the underlying protocol.
#[derive(Clone)]
pub struct Extensions {
    // Inline the common 0/1-extension case and use a 4-slot flat array for 2–4 extensions
    // before spilling to a boxed HashMap, eliminating hash-table allocation on typical requests.
    inner: ExtensionsInner,
}

impl Default for Extensions {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Extensions {
    /// Create an empty `Extensions`.
    #[inline]
    pub const fn new() -> Extensions {
        Extensions {
            inner: ExtensionsInner::Empty,
        }
    }

    fn insert_boxed(&mut self, tid: TypeId, val: BoxedExt) {
        match std::mem::replace(&mut self.inner, ExtensionsInner::Empty) {
            ExtensionsInner::Empty => {
                self.inner = ExtensionsInner::One(tid, val);
            }
            ExtensionsInner::One(old_tid, old_val) => {
                if old_tid == tid {
                    self.inner = ExtensionsInner::One(tid, val);
                } else {
                    self.inner = ExtensionsInner::Small(Box::new([
                        Some((old_tid, old_val)),
                        Some((tid, val)),
                        None,
                        None,
                    ]));
                }
            }
            ExtensionsInner::Small(mut slots) => {
                let mut empty_idx = None;
                for (idx, slot) in slots.iter_mut().enumerate() {
                    match slot {
                        Some((slot_tid, slot_val)) if *slot_tid == tid => {
                            *slot_val = val;
                            self.inner = ExtensionsInner::Small(slots);
                            return;
                        }
                        None if empty_idx.is_none() => empty_idx = Some(idx),
                        _ => {}
                    }
                }
                if let Some(idx) = empty_idx {
                    slots[idx] = Some((tid, val));
                    self.inner = ExtensionsInner::Small(slots);
                } else {
                    let mut map = Box::new(AnyMap::with_capacity_and_hasher(
                        SMALL_CAP + 1,
                        Default::default(),
                    ));
                    for slot in slots.iter_mut() {
                        if let Some((k, v)) = slot.take() {
                            map.insert(k, v);
                        }
                    }
                    map.insert(tid, val);
                    self.inner = ExtensionsInner::Many(map);
                }
            }
            ExtensionsInner::Many(mut map) => {
                map.insert(tid, val);
                self.inner = ExtensionsInner::Many(map);
            }
        }
    }

    /// Insert a type into this `Extensions`.
    ///
    /// If a extension of this type already existed, it will
    /// be returned and replaced with the new one.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// assert!(ext.insert(5i32).is_none());
    /// assert!(ext.insert(4u8).is_none());
    /// assert_eq!(ext.insert(9i32), Some(5i32));
    /// ```
    pub fn insert<T: Clone + Send + Sync + 'static>(&mut self, val: T) -> Option<T> {
        let tid = TypeId::of::<T>();
        match std::mem::replace(&mut self.inner, ExtensionsInner::Empty) {
            ExtensionsInner::Empty => {
                self.inner = ExtensionsInner::One(tid, Box::new(val));
                None
            }
            ExtensionsInner::One(old_tid, old_val) => {
                if old_tid == tid {
                    self.inner = ExtensionsInner::One(tid, Box::new(val));
                    old_val.into_any().downcast().ok().map(|boxed| *boxed)
                } else {
                    self.inner = ExtensionsInner::Small(Box::new([
                        Some((old_tid, old_val)),
                        Some((tid, Box::new(val))),
                        None,
                        None,
                    ]));
                    None
                }
            }
            ExtensionsInner::Small(mut slots) => {
                let mut empty_idx = None;
                for (idx, slot) in slots.iter_mut().enumerate() {
                    match slot {
                        Some((slot_tid, slot_val)) if *slot_tid == tid => {
                            let old = std::mem::replace(slot_val, Box::new(val));
                            self.inner = ExtensionsInner::Small(slots);
                            return old.into_any().downcast().ok().map(|boxed| *boxed);
                        }
                        None if empty_idx.is_none() => empty_idx = Some(idx),
                        _ => {}
                    }
                }
                if let Some(idx) = empty_idx {
                    slots[idx] = Some((tid, Box::new(val)));
                    self.inner = ExtensionsInner::Small(slots);
                    None
                } else {
                    let mut map = Box::new(AnyMap::with_capacity_and_hasher(
                        SMALL_CAP + 1,
                        Default::default(),
                    ));
                    for slot in slots.iter_mut() {
                        if let Some((k, v)) = slot.take() {
                            map.insert(k, v);
                        }
                    }
                    let prev = map.insert(tid, Box::new(val));
                    self.inner = ExtensionsInner::Many(map);
                    prev.and_then(|boxed| boxed.into_any().downcast().ok().map(|boxed| *boxed))
                }
            }
            ExtensionsInner::Many(mut map) => {
                let prev = map.insert(tid, Box::new(val));
                self.inner = ExtensionsInner::Many(map);
                prev.and_then(|boxed| boxed.into_any().downcast().ok().map(|boxed| *boxed))
            }
        }
    }

    /// Get a reference to a type previously inserted on this `Extensions`.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// assert!(ext.get::<i32>().is_none());
    /// ext.insert(5i32);
    ///
    /// assert_eq!(ext.get::<i32>(), Some(&5i32));
    /// ```
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        let tid = TypeId::of::<T>();
        match &self.inner {
            ExtensionsInner::Empty => None,
            ExtensionsInner::One(slot_tid, val) => {
                (*slot_tid == tid).then(|| (**val).as_any().downcast_ref().expect("TypeId matched"))
            }
            ExtensionsInner::Small(slots) => {
                for (slot_tid, val) in slots.iter().flatten() {
                    if *slot_tid == tid {
                        return (**val).as_any().downcast_ref();
                    }
                }
                None
            }
            ExtensionsInner::Many(map) => map
                .get(&tid)
                .and_then(|boxed| (**boxed).as_any().downcast_ref()),
        }
    }

    /// Get a mutable reference to a type previously inserted on this `Extensions`.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// ext.insert(String::from("Hello"));
    /// ext.get_mut::<String>().unwrap().push_str(" World");
    ///
    /// assert_eq!(ext.get::<String>().unwrap(), "Hello World");
    /// ```
    pub fn get_mut<T: Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        let tid = TypeId::of::<T>();
        match &mut self.inner {
            ExtensionsInner::Empty => None,
            ExtensionsInner::One(slot_tid, val) => (*slot_tid == tid)
                .then(|| (**val).as_any_mut().downcast_mut().expect("TypeId matched")),
            ExtensionsInner::Small(slots) => {
                for (slot_tid, val) in slots.iter_mut().flatten() {
                    if *slot_tid == tid {
                        return (**val).as_any_mut().downcast_mut();
                    }
                }
                None
            }
            ExtensionsInner::Many(map) => map
                .get_mut(&tid)
                .and_then(|boxed| (**boxed).as_any_mut().downcast_mut()),
        }
    }

    /// Get a mutable reference to a type, inserting `value` if not already present on this
    /// `Extensions`.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// *ext.get_or_insert(1i32) += 2;
    ///
    /// assert_eq!(*ext.get::<i32>().unwrap(), 3);
    /// ```
    pub fn get_or_insert<T: Clone + Send + Sync + 'static>(&mut self, value: T) -> &mut T {
        self.get_or_insert_with(|| value)
    }

    /// Get a mutable reference to a type, inserting the value created by `f` if not already present
    /// on this `Extensions`.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// *ext.get_or_insert_with(|| 1i32) += 2;
    ///
    /// assert_eq!(*ext.get::<i32>().unwrap(), 3);
    /// ```
    pub fn get_or_insert_with<T: Clone + Send + Sync + 'static, F: FnOnce() -> T>(
        &mut self,
        f: F,
    ) -> &mut T {
        if self.get::<T>().is_none() {
            self.insert(f());
        }
        self.get_mut::<T>().expect("just inserted")
    }

    /// Get a mutable reference to a type, inserting the type's default value if not already present
    /// on this `Extensions`.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// *ext.get_or_insert_default::<i32>() += 2;
    ///
    /// assert_eq!(*ext.get::<i32>().unwrap(), 2);
    /// ```
    pub fn get_or_insert_default<T: Default + Clone + Send + Sync + 'static>(&mut self) -> &mut T {
        self.get_or_insert_with(T::default)
    }

    /// Remove a type from this `Extensions`.
    ///
    /// If a extension of this type existed, it will be returned.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// ext.insert(5i32);
    /// assert_eq!(ext.remove::<i32>(), Some(5i32));
    /// assert!(ext.get::<i32>().is_none());
    /// ```
    pub fn remove<T: Send + Sync + 'static>(&mut self) -> Option<T> {
        let tid = TypeId::of::<T>();
        match &mut self.inner {
            ExtensionsInner::Empty => None,
            ExtensionsInner::One(slot_tid, _) if *slot_tid == tid => {
                match std::mem::replace(&mut self.inner, ExtensionsInner::Empty) {
                    ExtensionsInner::One(_, val) => {
                        val.into_any().downcast().ok().map(|boxed| *boxed)
                    }
                    _ => unreachable!(),
                }
            }
            ExtensionsInner::One(_, _) => None,
            ExtensionsInner::Small(slots) => {
                for slot in slots.iter_mut() {
                    if slot.as_ref().is_some_and(|(slot_tid, _)| *slot_tid == tid) {
                        let (_, val) = slot.take().expect("checked is_some");
                        return val.into_any().downcast().ok().map(|boxed| *boxed);
                    }
                }
                None
            }
            ExtensionsInner::Many(map) => map
                .remove(&tid)
                .and_then(|boxed| boxed.into_any().downcast().ok().map(|boxed| *boxed)),
        }
    }

    /// Clear the `Extensions` of all inserted extensions.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// ext.insert(5i32);
    /// ext.clear();
    ///
    /// assert!(ext.get::<i32>().is_none());
    /// ```
    #[inline]
    pub fn clear(&mut self) {
        self.inner = ExtensionsInner::Empty;
    }

    /// Check whether the extension set is empty or not.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// assert!(ext.is_empty());
    /// ext.insert(5i32);
    /// assert!(!ext.is_empty());
    /// ```
    #[inline]
    pub fn is_empty(&self) -> bool {
        match &self.inner {
            ExtensionsInner::Empty => true,
            ExtensionsInner::One(_, _) => false,
            ExtensionsInner::Small(slots) => slots.iter().all(Option::is_none),
            ExtensionsInner::Many(map) => map.is_empty(),
        }
    }

    /// Get the number of extensions available.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext = Extensions::new();
    /// assert_eq!(ext.len(), 0);
    /// ext.insert(5i32);
    /// assert_eq!(ext.len(), 1);
    /// ```
    #[inline]
    pub fn len(&self) -> usize {
        match &self.inner {
            ExtensionsInner::Empty => 0,
            ExtensionsInner::One(_, _) => 1,
            ExtensionsInner::Small(slots) => slots.iter().flatten().count(),
            ExtensionsInner::Many(map) => map.len(),
        }
    }

    /// Extends `self` with another `Extensions`.
    ///
    /// If an instance of a specific type exists in both, the one in `self` is overwritten with the
    /// one from `other`.
    ///
    /// # Example
    ///
    /// ```
    /// # use rmcp::model::Extensions;
    /// let mut ext_a = Extensions::new();
    /// ext_a.insert(8u8);
    /// ext_a.insert(16u16);
    ///
    /// let mut ext_b = Extensions::new();
    /// ext_b.insert(4u8);
    /// ext_b.insert("hello");
    ///
    /// ext_a.extend(ext_b);
    /// assert_eq!(ext_a.len(), 3);
    /// assert_eq!(ext_a.get::<u8>(), Some(&4u8));
    /// assert_eq!(ext_a.get::<u16>(), Some(&16u16));
    /// assert_eq!(ext_a.get::<&'static str>().copied(), Some("hello"));
    /// ```
    pub fn extend(&mut self, other: Self) {
        if matches!(self.inner, ExtensionsInner::Empty) {
            self.inner = other.inner;
            return;
        }
        match other.inner {
            ExtensionsInner::Empty => {}
            ExtensionsInner::One(tid, val) => self.insert_boxed(tid, val),
            ExtensionsInner::Small(slots) => {
                for (tid, val) in slots.into_iter().flatten() {
                    self.insert_boxed(tid, val);
                }
            }
            ExtensionsInner::Many(map) => {
                if let ExtensionsInner::Many(self_map) = &mut self.inner {
                    self_map.extend(*map);
                } else {
                    for (tid, val) in *map {
                        self.insert_boxed(tid, val);
                    }
                }
            }
        }
    }
}

impl fmt::Debug for Extensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Extensions").finish()
    }
}

trait AnyClone: Any {
    fn clone_box(&self) -> Box<dyn AnyClone + Send + Sync>;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn into_any(self: Box<Self>) -> Box<dyn Any>;
}

impl<T: Clone + Send + Sync + 'static> AnyClone for T {
    fn clone_box(&self) -> Box<dyn AnyClone + Send + Sync> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

impl Clone for Box<dyn AnyClone + Send + Sync> {
    fn clone(&self) -> Self {
        (**self).clone_box()
    }
}

#[test]
fn test_extensions() {
    #[derive(Clone, Debug, PartialEq)]
    struct MyType(i32);

    let mut extensions = Extensions::new();

    extensions.insert(5i32);
    extensions.insert(MyType(10));

    assert_eq!(extensions.get(), Some(&5i32));
    assert_eq!(extensions.get_mut(), Some(&mut 5i32));

    let ext2 = extensions.clone();

    assert_eq!(extensions.remove::<i32>(), Some(5i32));
    assert!(extensions.get::<i32>().is_none());

    // clone still has it
    assert_eq!(ext2.get(), Some(&5i32));
    assert_eq!(ext2.get(), Some(&MyType(10)));

    assert_eq!(extensions.get::<bool>(), None);
    assert_eq!(extensions.get(), Some(&MyType(10)));
}

#[test]
fn test_extensions_transitions_and_spill() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Extensions>();

    let mut ext = Extensions::new();
    assert!(ext.is_empty());
    assert_eq!(ext.len(), 0);

    // Empty -> One
    assert_eq!(ext.insert(10u8), None);
    assert_eq!(ext.len(), 1);
    assert_eq!(ext.insert(20u8), Some(10u8));
    assert_eq!(ext.get::<u8>(), Some(&20u8));
    let clone_one = ext.clone();
    assert_eq!(clone_one.get::<u8>(), Some(&20u8));

    // One -> Small (2..=4)
    assert_eq!(ext.insert(30u16), None);
    assert_eq!(ext.insert(40u32), None);
    assert_eq!(ext.insert(50u64), None);
    assert_eq!(ext.len(), 4);
    assert_eq!(ext.get::<u8>(), Some(&20u8));
    assert_eq!(ext.get::<u16>(), Some(&30u16));
    assert_eq!(ext.get::<u32>(), Some(&40u32));
    assert_eq!(ext.get::<u64>(), Some(&50u64));
    assert_eq!(ext.insert(60u64), Some(50u64));
    assert_eq!(ext.remove::<u16>(), Some(30u16));
    assert_eq!(ext.len(), 3);
    *ext.get_or_insert_default::<i128>() += 5;
    assert_eq!(ext.get::<i128>(), Some(&5));
    let clone_small = ext.clone();
    assert_eq!(clone_small.get::<i128>(), Some(&5));

    // Small -> Many (5+)
    assert_eq!(ext.insert(String::from("fifth")), None);
    assert_eq!(ext.len(), 5);
    assert_eq!(ext.insert(true), None);
    assert_eq!(ext.len(), 6);
    assert_eq!(ext.get::<String>().map(String::as_str), Some("fifth"));
    assert_eq!(ext.get::<bool>(), Some(&true));
    assert_eq!(ext.remove::<u8>(), Some(20u8));
    assert_eq!(ext.remove::<u8>(), None);

    // Extend across Small + Many
    let mut a = Extensions::new();
    a.insert(1u8);
    let mut b = Extensions::new();
    b.insert(2u8);
    b.insert(3u16);
    b.insert(4u32);
    b.insert(5u64);
    b.insert(String::from("ok"));
    a.extend(b);
    assert_eq!(a.len(), 5);
    assert_eq!(a.get::<u8>(), Some(&2u8));
    assert_eq!(a.get::<String>().map(String::as_str), Some("ok"));

    a.clear();
    assert!(a.is_empty());
    assert_eq!(a.len(), 0);
}
