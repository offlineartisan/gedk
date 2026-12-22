//! Typed retained entity handles (`Entity<T>`, `WeakEntity<T>`), `EventEmitter`, `Subscription`, and `Global`.

use std::any::TypeId;
use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::rc::{Rc, Weak};

use crate::app::{App, AppContext, Context};

/// Unique identifier for a retained entity stored inside [`App`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityId(pub u64);

impl EntityId {
    pub const fn raw(self) -> u64 {
        self.0
    }
}

pub(crate) struct EntityRefCount {
    pub app_id: u64,
    pub id: EntityId,
    pub type_id: TypeId,
    pub dropped_queue: Rc<std::cell::RefCell<Vec<EntityId>>>,
}

impl Drop for EntityRefCount {
    fn drop(&mut self) {
        self.dropped_queue.borrow_mut().push(self.id);
    }
}

/// Strong typed handle to an entity of type `T` retained inside [`App`].
pub struct Entity<T: 'static> {
    pub(crate) rc: Rc<EntityRefCount>,
    pub(crate) _marker: PhantomData<fn() -> T>,
}

impl<T: 'static> Clone for Entity<T> {
    fn clone(&self) -> Self {
        Self {
            rc: Rc::clone(&self.rc),
            _marker: PhantomData,
        }
    }
}

impl<T: 'static> std::fmt::Debug for Entity<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entity")
            .field("app_id", &self.rc.app_id)
            .field("id", &self.rc.id)
            .finish()
    }
}

impl<T: 'static> PartialEq for Entity<T> {
    fn eq(&self, other: &Self) -> bool {
        self.rc.app_id == other.rc.app_id && self.rc.id == other.rc.id
    }
}

impl<T: 'static> Eq for Entity<T> {}

impl<T: 'static> Hash for Entity<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.rc.app_id.hash(state);
        self.rc.id.hash(state);
    }
}

impl<T: 'static> Entity<T> {
    pub fn entity_id(&self) -> EntityId {
        self.rc.id
    }

    pub(crate) fn app_id(&self) -> u64 {
        self.rc.app_id
    }

    pub fn downgrade(&self) -> WeakEntity<T> {
        WeakEntity {
            weak: Rc::downgrade(&self.rc),
            app_id: self.rc.app_id,
            id: self.rc.id,
            _marker: PhantomData,
        }
    }

    pub fn into_any(self) -> AnyEntity {
        AnyEntity { rc: self.rc }
    }

    pub fn read<'a>(&self, cx: &'a App) -> &'a T {
        cx.read_entity(self)
    }

    pub fn update<R>(
        &self,
        cx: &mut impl AppContext,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R {
        cx.update_entity(self, update)
    }
}

/// Non-owning weak handle to an entity of type `T`.
pub struct WeakEntity<T: 'static> {
    pub(crate) weak: Weak<EntityRefCount>,
    pub(crate) app_id: u64,
    pub(crate) id: EntityId,
    pub(crate) _marker: PhantomData<fn() -> T>,
}

impl<T: 'static> Clone for WeakEntity<T> {
    fn clone(&self) -> Self {
        Self {
            weak: Weak::clone(&self.weak),
            app_id: self.app_id,
            id: self.id,
            _marker: PhantomData,
        }
    }
}

impl<T: 'static> std::fmt::Debug for WeakEntity<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeakEntity")
            .field("app_id", &self.app_id)
            .field("id", &self.id)
            .finish()
    }
}

impl<T: 'static> PartialEq for WeakEntity<T> {
    fn eq(&self, other: &Self) -> bool {
        self.app_id == other.app_id && self.id == other.id
    }
}

impl<T: 'static> Eq for WeakEntity<T> {}

impl<T: 'static> Hash for WeakEntity<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.app_id.hash(state);
        self.id.hash(state);
    }
}

impl<T: 'static> WeakEntity<T> {
    pub fn entity_id(&self) -> EntityId {
        self.id
    }

    pub fn upgrade(&self) -> Option<Entity<T>> {
        self.weak.upgrade().map(|rc| Entity {
            rc,
            _marker: PhantomData,
        })
    }

    pub fn read_with<R>(&self, cx: &App, f: impl FnOnce(&T, &App) -> R) -> Option<R> {
        let entity = self.upgrade()?;
        let val = cx.try_read_entity(&entity)?;
        Some(f(val, cx))
    }

    /// Reads this entity from an [`crate::app::AsyncApp`] task, returning `None` if dropped.
    pub fn read_async<R>(&self, cx: &crate::app::AsyncApp, f: impl FnOnce(&T) -> R) -> Option<R> {
        let entity = self.upgrade()?;
        Some(cx.read_entity(&entity, f))
    }

    pub fn update<R>(
        &self,
        cx: &mut impl crate::app::EntityUpdateContext,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R> {
        let entity = self.upgrade()?;
        cx.try_update_entity_any(&entity, update)
    }
}

/// Type-erased strong entity handle.
#[derive(Clone)]
pub struct AnyEntity {
    pub(crate) rc: Rc<EntityRefCount>,
}

impl std::fmt::Debug for AnyEntity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnyEntity")
            .field("app_id", &self.rc.app_id)
            .field("id", &self.rc.id)
            .finish()
    }
}

impl PartialEq for AnyEntity {
    fn eq(&self, other: &Self) -> bool {
        self.rc.app_id == other.rc.app_id && self.rc.id == other.rc.id
    }
}

impl Eq for AnyEntity {}

impl Hash for AnyEntity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.rc.app_id.hash(state);
        self.rc.id.hash(state);
    }
}

impl AnyEntity {
    pub fn entity_id(&self) -> EntityId {
        self.rc.id
    }

    pub fn downcast<T: 'static>(self) -> Result<Entity<T>, Self> {
        if self.rc.type_id == TypeId::of::<T>() {
            Ok(Entity {
                rc: self.rc,
                _marker: PhantomData,
            })
        } else {
            Err(self)
        }
    }
}

/// Marker trait indicating that entity type `Self` can emit typed events of type `E`.
pub trait EventEmitter<E: 'static>: 'static {}

/// Marker trait for singleton global state stored inside [`App`].
pub trait Global: 'static {}

/// Active observer or event subscription handle. Dropping cancels the subscription unless
/// [`Self::detach`] is called.
pub struct Subscription {
    cancel: Option<Box<dyn FnOnce()>>,
    detached: Cell<bool>,
}

impl Subscription {
    pub(crate) fn new(cancel: impl FnOnce() + 'static) -> Self {
        Self {
            cancel: Some(Box::new(cancel)),
            detached: Cell::new(false),
        }
    }

    /// Detaches this subscription so it remains active until the target or subscriber entity drops.
    pub fn detach(self) {
        self.detached.set(true);
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if !self.detached.get()
            && let Some(cancel) = self.cancel.take()
        {
            cancel();
        }
    }
}
