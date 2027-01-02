//! Mods: code of a server owner that changes the world after each tick. See [`export_mod!`].

use std::cell::RefCell;

pub use overtick_types::{ModCommand, ModInput, ModOutput};

thread_local! {
    static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[doc(hidden)]
pub fn alloc(len: i32) -> i32 {
    BUFFER.with_borrow_mut(|buffer| {
        buffer.resize(usize::try_from(len).unwrap_or(0), 0);
        buffer.as_ptr() as usize as i32
    })
}

/// The address of the output in the upper half, and its length in the lower one; 0 if the input is
/// of another version.
#[doc(hidden)]
pub fn run(turn: fn(&ModInput<'_>) -> ModOutput) -> i64 {
    BUFFER.with_borrow_mut(|buffer| {
        let Ok((input, [])) = postcard::take_from_bytes(buffer) else { return 0 };
        let Ok(output) = postcard::to_allocvec(&turn(&input)) else { return 0 };
        *buffer = output;
        ((buffer.as_ptr() as usize as i64) << 32) | buffer.len() as i64
    })
}

/// Exports `fn(&ModInput<'_>) -> ModOutput` as a mod for `overtick serve --mod FILE`.
///
/// It runs in a fresh instance on each tick, so it keeps nothing but [`ModOutput::state`].
#[macro_export]
macro_rules! export_mod {
    ($turn:path) => {
        #[cfg(target_arch = "wasm32")]
        #[allow(unsafe_code)]
        mod __overtick_mod_export {
            use super::*;

            #[unsafe(no_mangle)]
            pub extern "C" fn overtick_mod_alloc(len: i32) -> i32 {
                $crate::mods::alloc(len)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn overtick_mod_turn() -> i64 {
                $crate::mods::run($turn)
            }
        }
    };
}
