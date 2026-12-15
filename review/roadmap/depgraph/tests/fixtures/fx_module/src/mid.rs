pub struct Ok1;
pub struct Ok2;
pub fn via_super() -> usize {
    // an inline relative path through super:: reaches the engine module
    let _ = super::high::inner::Deep;
    // and crate::Thing is a re-export of high::Thing
    let _t: crate::Thing = crate::Thing;
    self::helper()
}
fn helper() -> usize { 0 }
