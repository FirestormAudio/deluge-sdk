//! An argument's type code, one per argument in a site record. Its bytes in a frame: each argument at its type's exact
//! width, little-endian; `Bool` one byte; `Str` a `u8` length and that many bytes.

/// An argument's type, by its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ArgType {
    U8 = 1,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    Bool,
    F32,
    F64,
    Str,
}

impl ArgType {
    /// The type a code names, if any.
    pub fn from_code(code: u8) -> Option<Self> {
        use ArgType::*;
        [U8, U16, U32, U64, I8, I16, I32, I64, Bool, F32, F64, Str]
            .get(usize::from(code).checked_sub(1)?)
            .copied()
    }

    /// Its argument's width in a frame; None for `Str`, whose width is its length byte's plus one.
    pub fn width(self) -> Option<usize> {
        use ArgType::*;
        Some(match self {
            U8 | I8 | Bool => 1,
            U16 | I16 => 2,
            U32 | I32 | F32 => 4,
            U64 | I64 | F64 => 8,
            Str => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ArgType;

    #[test]
    fn each_code_names_its_type_and_reads_back() {
        for code in 1..=12u8 {
            assert_eq!(ArgType::from_code(code).map(|t| t as u8), Some(code));
        }
        assert_eq!(ArgType::from_code(0), None);
        assert_eq!(ArgType::from_code(13), None);
        assert_eq!(
            (
                ArgType::U16.width(),
                ArgType::F64.width(),
                ArgType::Str.width()
            ),
            (Some(2), Some(8), None)
        );
    }
}
