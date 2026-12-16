//! The `ALTER SESSION` display-parameter registry, shared through the
//! parser-free compiler port.

pub use trixdb_compiler_port::policy::{
    DISPLAY_PARAMETER_DEFAULTS, display_parameter_default, is_display_parameter,
};
