//! Lock-free published snapshot cells for `AppService` views.
//!
//! Writers mutate through a guard (keeping existing `read`/`write`/`lock`
//! call sites intact) and automatically publish a fresh `Arc` into `ArcSwap`
//! when the guard drops. `AppService::snapshot` only calls `.load()`, which
//! performs an atomic pointer load without acquiring any lock.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use arc_swap::{ArcSwap, ArcSwapOption};
use parking_lot::{RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Publishes `Arc<T>` on every write guard drop.
pub(crate) struct PublishedCell<T: Clone> {
    inner: RwLock<T>,
    published: ArcSwap<T>,
}

impl<T: Clone> PublishedCell<T> {
    pub(crate) fn new(initial: T) -> Self {
        let published = ArcSwap::from_pointee(initial.clone());
        Self {
            inner: RwLock::new(initial),
            published,
        }
    }

    pub(crate) fn load(&self) -> Arc<T> {
        self.published.load_full()
    }

    pub(crate) fn read(&self) -> RwLockReadGuard<'_, T> {
        self.inner.read()
    }

    pub(crate) fn write(&self) -> PublishedWriteGuard<'_, T> {
        PublishedWriteGuard {
            guard: self.inner.write(),
            published: &self.published,
        }
    }

    /// Alias for mutex-style call sites.
    pub(crate) fn lock(&self) -> PublishedWriteGuard<'_, T> {
        self.write()
    }
}

impl<T: Clone + Default> Default for PublishedCell<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

pub(crate) struct PublishedWriteGuard<'a, T: Clone> {
    guard: RwLockWriteGuard<'a, T>,
    published: &'a ArcSwap<T>,
}

impl<T: Clone> Deref for PublishedWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T: Clone> DerefMut for PublishedWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<T: Clone> Drop for PublishedWriteGuard<'_, T> {
    fn drop(&mut self) {
        self.published.store(Arc::new(self.guard.clone()));
    }
}

/// Publishes `Option<Arc<T>>` on every write guard drop.
pub(crate) struct PublishedOption<T: Clone> {
    inner: RwLock<Option<T>>,
    published: ArcSwapOption<T>,
}

impl<T: Clone> PublishedOption<T> {
    pub(crate) fn new(initial: Option<T>) -> Self {
        let published = ArcSwapOption::new(initial.as_ref().map(|v| Arc::new(v.clone())));
        Self {
            inner: RwLock::new(initial),
            published,
        }
    }

    pub(crate) fn load(&self) -> Option<Arc<T>> {
        self.published.load_full()
    }

    pub(crate) fn read(&self) -> RwLockReadGuard<'_, Option<T>> {
        self.inner.read()
    }

    pub(crate) fn write(&self) -> PublishedOptionGuard<'_, T> {
        PublishedOptionGuard {
            guard: self.inner.write(),
            published: &self.published,
        }
    }
}

impl<T: Clone> Default for PublishedOption<T> {
    fn default() -> Self {
        Self::new(None)
    }
}

pub(crate) struct PublishedOptionGuard<'a, T: Clone> {
    guard: RwLockWriteGuard<'a, Option<T>>,
    published: &'a ArcSwapOption<T>,
}

impl<T: Clone> Deref for PublishedOptionGuard<'_, T> {
    type Target = Option<T>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T: Clone> DerefMut for PublishedOptionGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<T: Clone> Drop for PublishedOptionGuard<'_, T> {
    fn drop(&mut self) {
        self.published
            .store(self.guard.as_ref().map(|v| Arc::new(v.clone())));
    }
}

/// Wraps `RwLock<Arc<T>>` and publishes the `Arc<T>` into `ArcSwap<T>` on drop.
pub(crate) struct PublishedArc<T> {
    inner: RwLock<Arc<T>>,
    published: ArcSwap<T>,
}

impl<T> PublishedArc<T> {
    pub(crate) fn new(initial: Arc<T>) -> Self {
        let published = ArcSwap::new(initial.clone());
        Self {
            inner: RwLock::new(initial),
            published,
        }
    }

    pub(crate) fn load(&self) -> Arc<T> {
        self.published.load_full()
    }

    pub(crate) fn read(&self) -> RwLockReadGuard<'_, Arc<T>> {
        self.inner.read()
    }

    pub(crate) fn write(&self) -> PublishedArcGuard<'_, T> {
        PublishedArcGuard {
            guard: self.inner.write(),
            published: &self.published,
        }
    }
}

pub(crate) struct PublishedArcGuard<'a, T> {
    guard: RwLockWriteGuard<'a, Arc<T>>,
    published: &'a ArcSwap<T>,
}

impl<T> Deref for PublishedArcGuard<'_, T> {
    type Target = Arc<T>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> DerefMut for PublishedArcGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<T> Drop for PublishedArcGuard<'_, T> {
    fn drop(&mut self) {
        self.published.store(self.guard.clone());
    }
}

/// Wraps `RwLock<Option<Arc<T>>>` and publishes into `ArcSwapOption<T>` on drop.
pub(crate) struct PublishedArcOption<T> {
    inner: RwLock<Option<Arc<T>>>,
    published: ArcSwapOption<T>,
}

impl<T> PublishedArcOption<T> {
    pub(crate) fn new(initial: Option<Arc<T>>) -> Self {
        let published = ArcSwapOption::new(initial.clone());
        Self {
            inner: RwLock::new(initial),
            published,
        }
    }

    pub(crate) fn load(&self) -> Option<Arc<T>> {
        self.published.load_full()
    }

    pub(crate) fn read(&self) -> RwLockReadGuard<'_, Option<Arc<T>>> {
        self.inner.read()
    }

    pub(crate) fn write(&self) -> PublishedArcOptionGuard<'_, T> {
        PublishedArcOptionGuard {
            guard: self.inner.write(),
            published: &self.published,
        }
    }
}

impl<T> Default for PublishedArcOption<T> {
    fn default() -> Self {
        Self::new(None)
    }
}

pub(crate) struct PublishedArcOptionGuard<'a, T> {
    guard: RwLockWriteGuard<'a, Option<Arc<T>>>,
    published: &'a ArcSwapOption<T>,
}

impl<T> Deref for PublishedArcOptionGuard<'_, T> {
    type Target = Option<Arc<T>>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> DerefMut for PublishedArcOptionGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<T> Drop for PublishedArcOptionGuard<'_, T> {
    fn drop(&mut self) {
        self.published.store(self.guard.clone());
    }
}

/// Projects `S -> V` into `ArcSwap<V>` whenever the write guard drops.
pub(crate) struct PublishedMapped<S, V> {
    inner: RwLock<S>,
    published: ArcSwap<V>,
    project: fn(&S) -> V,
}

impl<S, V> PublishedMapped<S, V> {
    pub(crate) fn new(initial: S, project: fn(&S) -> V) -> Self {
        let published = ArcSwap::from_pointee(project(&initial));
        Self {
            inner: RwLock::new(initial),
            published,
            project,
        }
    }

    pub(crate) fn load(&self) -> Arc<V> {
        self.published.load_full()
    }

    pub(crate) fn read(&self) -> RwLockReadGuard<'_, S> {
        self.inner.read()
    }

    pub(crate) fn write(&self) -> PublishedMappedGuard<'_, S, V> {
        PublishedMappedGuard {
            guard: self.inner.write(),
            published: &self.published,
            project: self.project,
        }
    }
}

pub(crate) struct PublishedMappedGuard<'a, S, V> {
    guard: RwLockWriteGuard<'a, S>,
    published: &'a ArcSwap<V>,
    project: fn(&S) -> V,
}

impl<S, V> Deref for PublishedMappedGuard<'_, S, V> {
    type Target = S;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<S, V> DerefMut for PublishedMappedGuard<'_, S, V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<S, V> Drop for PublishedMappedGuard<'_, S, V> {
    fn drop(&mut self) {
        self.published.store(Arc::new((self.project)(&self.guard)));
    }
}

/// Projects `S -> Option<V>` into `ArcSwapOption<V>` whenever the lock guard drops.
pub(crate) struct PublishedMappedOption<S, V> {
    inner: RwLock<S>,
    published: ArcSwapOption<V>,
    project: fn(&S) -> Option<V>,
}

impl<S, V> PublishedMappedOption<S, V> {
    pub(crate) fn new(initial: S, project: fn(&S) -> Option<V>) -> Self {
        let published = ArcSwapOption::new(project(&initial).map(Arc::new));
        Self {
            inner: RwLock::new(initial),
            published,
            project,
        }
    }

    pub(crate) fn load(&self) -> Option<Arc<V>> {
        self.published.load_full()
    }

    pub(crate) fn lock(&self) -> PublishedMappedOptionGuard<'_, S, V> {
        PublishedMappedOptionGuard {
            guard: self.inner.write(),
            published: &self.published,
            project: self.project,
        }
    }
}

pub(crate) struct PublishedMappedOptionGuard<'a, S, V> {
    guard: RwLockWriteGuard<'a, S>,
    published: &'a ArcSwapOption<V>,
    project: fn(&S) -> Option<V>,
}

impl<S, V> Deref for PublishedMappedOptionGuard<'_, S, V> {
    type Target = S;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<S, V> DerefMut for PublishedMappedOptionGuard<'_, S, V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<S, V> Drop for PublishedMappedOptionGuard<'_, S, V> {
    fn drop(&mut self) {
        self.published
            .store((self.project)(&self.guard).map(Arc::new));
    }
}
