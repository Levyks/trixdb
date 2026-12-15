pub mod inner;
use crate::low;
use crate::mid::Ok1;
pub struct Thing;
pub struct Other;
pub use self::inner::Deep;
pub fn go() { let _ = (low::parse as fn(_) -> _, Ok1); }
