//! ONNX Runtime is built with glibc 2.38, whose headers rename these C functions. Forwarding
//! them to the old names lets twin run on older systems too, such as Debian 12. The only
//! difference: the new ones also read binary numbers ("0b1"), which ONNX Runtime does not use.
use std::ffi::{c_char, c_int, c_long, c_longlong, c_ulong, c_ulonglong};

macro_rules! forward {
    ($($new:ident => $old:ident -> $number:ty;)*) => {
        unsafe extern "C" {
            $(fn $old(text: *const c_char, end: *mut *mut c_char, base: c_int) -> $number;)*
        }
        $(
            #[unsafe(no_mangle)]
            unsafe extern "C" fn $new(text: *const c_char, end: *mut *mut c_char, base: c_int) -> $number {
                // SAFETY: the same arguments, under the same contract.
                unsafe { $old(text, end, base) }
            }
        )*
    };
}

forward! {
    __isoc23_strtol => strtol -> c_long;
    __isoc23_strtoul => strtoul -> c_ulong;
    __isoc23_strtoll => strtoll -> c_longlong;
    __isoc23_strtoull => strtoull -> c_ulonglong;
}
