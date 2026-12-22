//! Typed actions and the `actions!` declaration macro.

use std::any::{Any, TypeId};
use std::fmt::Debug;

/// A typed, dispatchable UI action (matched by keybindings or dispatched programmatically).
pub trait Action: Any + Debug + Send + Sync + 'static {
    /// Stable human-readable action identifier (e.g. `"editor::Save"`).
    fn name(&self) -> &'static str;

    /// Clones the action into a type-erased box.
    fn boxed_clone(&self) -> Box<dyn Action>;

    /// Downcast bridge.
    fn as_any(&self) -> &dyn Any;

    /// Returns the concrete [`TypeId`] of the action.
    fn action_type_id(&self) -> TypeId {
        TypeId::of::<Self>()
    }
}

/// Declares zero-sized unit actions in a namespace, providing `actions!` macro.
///
/// ```
/// gedk::actions!(demo, [Increment, Decrement, Reset]);
/// ```
#[macro_export]
macro_rules! actions {
    ($namespace:ident, [$($name:ident),* $(,)?]) => {
        $(
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
            pub struct $name;

            impl $crate::Action for $name {
                fn name(&self) -> &'static str {
                    concat!(stringify!($namespace), "::", stringify!($name))
                }

                fn boxed_clone(&self) -> Box<dyn $crate::Action> {
                    Box::new(*self)
                }

                fn as_any(&self) -> &dyn std::any::Any {
                    self
                }
            }
        )*
    };
}
