//! The app's execution contexts, which a span records: its own (an executor's tier, a core) outside an interrupt
//! slot, and the interrupts whose handlers run those contexts. One image has one implementation, bound at link time
//! by [`set_contexts!`](crate::set_contexts), so a span's context is a direct call; an image without one fails to
//! link.

/// What the app tells the emitter about its contexts.
pub trait Contexts {
    /// The context running now, below 16 (16 and up are interrupt slots).
    fn current() -> u8;
    /// Interrupts whose handlers run one of the app's own contexts: they get no slot, and a span inside one is on
    /// that context's track.
    const OWN_IRQS: &'static [u16] = &[];
}

/// Binds `$t: Contexts` as this image's contexts. Once per image, in the binary or a crate it links.
#[macro_export]
macro_rules! set_contexts {
    ($t:ty) => {
        #[unsafe(no_mangle)]
        fn _deluge_events_context() -> u8 {
            <$t as $crate::Contexts>::current()
        }
        #[unsafe(no_mangle)]
        static _DELUGE_EVENTS_OWN_IRQS: &[u16] = <$t as $crate::Contexts>::OWN_IRQS;
    };
}

unsafe extern "Rust" {
    fn _deluge_events_context() -> u8;
    static _DELUGE_EVENTS_OWN_IRQS: &'static [u16];
}

/// The context running now, by the app's [`Contexts`].
pub(crate) fn current() -> u8 {
    // SAFETY: `set_contexts!` defines it with this signature.
    unsafe { _deluge_events_context() }
}

/// Whether interrupt @p irq's handler runs one of the app's own contexts.
#[cfg_attr(not(feature = "floor-trace"), allow(dead_code))]
pub(crate) fn is_own_irq(irq: u16) -> bool {
    // SAFETY: `set_contexts!` defines it as a `&'static [u16]`.
    unsafe { _DELUGE_EVENTS_OWN_IRQS }.contains(&irq)
}

#[cfg(test)]
pub(crate) mod tests {
    /// The contexts the crate's tests run with: context 2, and interrupts 8 and 9 the app's own.
    pub struct Fixed;
    impl crate::Contexts for Fixed {
        fn current() -> u8 {
            2
        }
        const OWN_IRQS: &'static [u16] = &[8, 9];
    }
    crate::set_contexts!(Fixed);

    #[test]
    fn a_span_body_ends_with_the_apps_context_and_its_end_bit() {
        let (b, n) = crate::span_body(&[0x40], false).unwrap();
        assert_eq!(&b[..n], &[0x40, 2]);
        let (b, n) = crate::span_body(&[0x40], true).unwrap();
        assert_eq!(&b[..n], &[0x40, 0x82]);
        assert!(crate::span_body(&[0; deluge_events::frame::MAX_FRAME], false).is_none());
    }

    #[test]
    fn the_apps_own_interrupts_are_its_contexts() {
        assert!(super::is_own_irq(8) && super::is_own_irq(9));
        assert!(!super::is_own_irq(73));
    }
}
