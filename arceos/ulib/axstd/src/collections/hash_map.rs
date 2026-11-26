//! A small hash map implemented with open addressing and linear probing.
//!
//! `alloc` only provides tree-based collections, but many programs expect a
//! `HashMap`. This implementation keeps the API close to the one in `std`:
//! [`HashMap::new`], [`insert`](HashMap::insert), [`get`](HashMap::get),
//! [`remove`](HashMap::remove) and iteration over `(&K, &V)` pairs.

use alloc::vec::Vec;
use core::fmt;
use core::hash::{BuildHasher, BuildHasherDefault, Hash, Hasher};

/// The default hasher used by [`HashMap`].
///
/// It implements the well-known FNV-1a algorithm, which is fast and good
/// enough for the small in-kernel maps used by ArceOS applications.
#[derive(Clone, Copy)]
pub struct DefaultHasher {
    hash: u64,
}

impl DefaultHasher {
    /// Creates a hasher with the FNV-1a initial state.
    pub const fn new() -> Self {
        Self {
            hash: 0xcbf2_9ce4_8422_2325,
        }
    }
}

impl Default for DefaultHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for DefaultHasher {
    fn finish(&self) -> u64 {
        self.hash
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.hash ^= byte as u64;
            self.hash = self.hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// The default [`BuildHasher`] type of [`HashMap`].
pub type DefaultBuildHasher = BuildHasherDefault<DefaultHasher>;

enum Bucket<K, V> {
    Empty,
    /// A removed entry. It keeps the probe sequence intact and can be reused.
    Deleted,
    Full(K, V),
}

/// A hash map with ownership of its keys and values.
pub struct HashMap<K, V, S = DefaultBuildHasher> {
    buckets: Vec<Bucket<K, V>>,
    len: usize,
    /// Number of [`Bucket::Deleted`] entries currently in `buckets`.
    tombstones: usize,
    hasher: S,
}

impl<K, V> HashMap<K, V, DefaultBuildHasher> {
    /// Creates an empty `HashMap`.
    pub fn new() -> Self {
        Self::with_hasher(DefaultBuildHasher::default())
    }

    /// Creates an empty `HashMap` that can hold at least `capacity` elements
    /// without reallocating.
    pub fn with_capacity(capacity: usize) -> Self
    where
        K: Eq + Hash,
    {
        let mut map = Self::new();
        map.reserve(capacity);
        map
    }
}

impl<K, V, S> HashMap<K, V, S> {
    /// Creates an empty `HashMap` using the given hasher builder.
    pub const fn with_hasher(hasher: S) -> Self {
        Self {
            buckets: Vec::new(),
            len: 0,
            tombstones: 0,
            hasher,
        }
    }

    /// Returns the number of elements in the map.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the map contains no elements.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the number of elements the map can hold without reallocating.
    pub fn capacity(&self) -> usize {
        self.buckets.len()
    }

    /// Removes all elements from the map.
    pub fn clear(&mut self) {
        self.buckets.clear();
        self.len = 0;
        self.tombstones = 0;
    }

    /// Iterates over the key-value pairs in an unspecified order.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter {
            inner: self.buckets.iter(),
        }
    }

    /// Iterates over the keys in an unspecified order.
    pub fn keys(&self) -> Keys<'_, K, V> {
        Keys { inner: self.iter() }
    }

    /// Iterates over the values in an unspecified order.
    pub fn values(&self) -> Values<'_, K, V> {
        Values { inner: self.iter() }
    }
}

impl<K, V, S> HashMap<K, V, S>
where
    K: Eq + Hash,
    S: BuildHasher,
{
    /// Reserves capacity for at least `additional` more elements.
    pub fn reserve(&mut self, additional: usize) {
        let needed = self.len + self.tombstones + additional;
        if needed * 4 > self.buckets.len() * 3 {
            let mut cap = self.buckets.len().max(8);
            while needed * 4 > cap * 3 {
                cap *= 2;
            }
            self.rehash(cap);
        }
    }

    /// Inserts a key-value pair, returning the previous value if the key was
    /// already present.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.reserve(1);
        let hash = self.hash_of(&key);
        let (idx, found) = self.probe(hash, |k| k == &key);
        if found {
            if let Bucket::Full(_, old) = &mut self.buckets[idx] {
                return Some(core::mem::replace(old, value));
            }
        }
        if matches!(&self.buckets[idx], Bucket::Deleted) {
            self.tombstones -= 1;
        }
        self.buckets[idx] = Bucket::Full(key, value);
        self.len += 1;
        None
    }

    /// Returns a reference to the value associated with `key`.
    pub fn get(&self, key: &K) -> Option<&V> {
        let (idx, found) = self.find(key)?;
        if found {
            if let Bucket::Full(_, value) = &self.buckets[idx] {
                return Some(value);
            }
        }
        None
    }

    /// Returns a mutable reference to the value associated with `key`.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        let (idx, found) = self.find(key)?;
        if found {
            if let Bucket::Full(_, value) = &mut self.buckets[idx] {
                return Some(value);
            }
        }
        None
    }

    /// Returns `true` if the map contains `key`.
    pub fn contains_key(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    /// Removes `key` from the map and returns its value.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        let (idx, found) = self.find(key)?;
        if !found {
            return None;
        }
        let old = core::mem::replace(&mut self.buckets[idx], Bucket::Deleted);
        self.len -= 1;
        self.tombstones += 1;
        if let Bucket::Full(_, value) = old {
            Some(value)
        } else {
            None
        }
    }

    /// Looks up the slot for `key`. Returns `None` if the map has no storage
    /// yet, otherwise `(slot, whether the key was found)`.
    fn find(&self, key: &K) -> Option<(usize, bool)> {
        if self.buckets.is_empty() {
            return None;
        }
        let hash = self.hash_of(key);
        Some(self.probe(hash, |k| k == key))
    }

    fn hash_of(&self, key: &K) -> usize {
        let mut hasher = self.hasher.build_hasher();
        key.hash(&mut hasher);
        hasher.finish() as usize
    }

    /// Probes from the home slot of `hash` until an empty slot is found.
    ///
    /// A deleted slot is remembered so the entry can reuse it, but probing
    /// continues to make sure the key is not stored later in the sequence.
    fn probe(&self, hash: usize, mut is_key: impl FnMut(&K) -> bool) -> (usize, bool) {
        let mask = self.buckets.len() - 1;
        let mut idx = hash & mask;
        let mut first_deleted = None;
        loop {
            match &self.buckets[idx] {
                Bucket::Empty => return (first_deleted.unwrap_or(idx), false),
                Bucket::Deleted => {
                    if first_deleted.is_none() {
                        first_deleted = Some(idx);
                    }
                }
                Bucket::Full(key, _) => {
                    if is_key(key) {
                        return (idx, true);
                    }
                }
            }
            idx = (idx + 1) & mask;
        }
    }

    fn rehash(&mut self, new_cap: usize) {
        let old = core::mem::take(&mut self.buckets);
        let mut buckets = Vec::with_capacity(new_cap);
        buckets.resize_with(new_cap, || Bucket::Empty);
        self.buckets = buckets;
        self.len = 0;
        self.tombstones = 0;
        for bucket in old {
            if let Bucket::Full(key, value) = bucket {
                self.insert(key, value);
            }
        }
    }
}

impl<K, V, S> Default for HashMap<K, V, S>
where
    S: Default,
{
    fn default() -> Self {
        Self::with_hasher(S::default())
    }
}

impl<K: fmt::Debug, V: fmt::Debug, S> fmt::Debug for HashMap<K, V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<'a, K, V, S> IntoIterator for &'a HashMap<K, V, S> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// An iterator over the entries of a [`HashMap`].
pub struct Iter<'a, K, V> {
    inner: core::slice::Iter<'a, Bucket<K, V>>,
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        for bucket in self.inner.by_ref() {
            if let Bucket::Full(key, value) = bucket {
                return Some((key, value));
            }
        }
        None
    }
}

/// An iterator over the keys of a [`HashMap`].
pub struct Keys<'a, K, V> {
    inner: Iter<'a, K, V>,
}

impl<'a, K, V> Iterator for Keys<'a, K, V> {
    type Item = &'a K;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(key, _)| key)
    }
}

/// An iterator over the values of a [`HashMap`].
pub struct Values<'a, K, V> {
    inner: Iter<'a, K, V>,
}

impl<'a, K, V> Iterator for Values<'a, K, V> {
    type Item = &'a V;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(_, value)| value)
    }
}
