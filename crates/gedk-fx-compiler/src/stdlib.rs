//! Compatibility façade over [`crate::packages`] for the `"gedk/std"` namespace.

pub use crate::packages::{
    PackageModule as StdlibModule, STD_MODULE_PREFIX, STD_SPECIFIER, is_stdlib_module_id,
    is_stdlib_specifier, load_by_id, module_by_id,
    resolve_relative_in_package as resolve_relative_in_stdlib, resolve_specifier,
    valid_specifiers_display,
};
