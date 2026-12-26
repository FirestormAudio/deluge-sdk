//! Argument types: each has its type code in the event format (`deluge_events::ArgType`) and its little-endian bytes.

use deluge_events::ArgType;

use crate::Body;

/// A type a site may take as an argument.
pub trait Arg {
    /// Its type code in the site's record.
    const CODE: u8;
    /// Appends its bytes to @p out.
    fn put(&self, out: &mut Body);
}

macro_rules! le_args {
    ($($t:ty => $code:ident),* $(,)?) => {$(
        impl Arg for $t {
            const CODE: u8 = ArgType::$code as u8;
            #[inline(always)]
            fn put(&self, out: &mut Body) {
                out.put_bytes(&self.to_le_bytes());
            }
        }
    )*};
}

le_args!(
    u8 => U8, u16 => U16, u32 => U32, u64 => U64,
    i8 => I8, i16 => I16, i32 => I32, i64 => I64,
    f32 => F32, f64 => F64,
);

#[cfg(target_pointer_width = "32")]
le_args!(usize => U32, isize => I32);
#[cfg(target_pointer_width = "64")]
le_args!(usize => U64, isize => I64);

impl Arg for bool {
    const CODE: u8 = ArgType::Bool as u8;
    #[inline(always)]
    fn put(&self, out: &mut Body) {
        out.put_bytes(&[u8::from(*self)]);
    }
}

/// A string: its length (one byte), then its bytes, cut to 255 and to the room the body has left.
impl Arg for str {
    const CODE: u8 = ArgType::Str as u8;
    fn put(&self, out: &mut Body) {
        let room = out.room().saturating_sub(1);
        let bytes = &self.as_bytes()[..self.len().min(255).min(room)];
        out.put_bytes(&[bytes.len() as u8]);
        out.put_bytes(bytes);
    }
}

impl<T: Arg + ?Sized> Arg for &T {
    const CODE: u8 = T::CODE;
    #[inline(always)]
    fn put(&self, out: &mut Body) {
        (**self).put(out);
    }
}
