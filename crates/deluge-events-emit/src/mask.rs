//! The device's interrupt mask, which the ring's writer and a stat's copy hold.

/// IRQ and FIQ masked until dropped, then the previous mask restored. Each asm statement is a compiler barrier.
pub struct Masked(u32);

impl Masked {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let cpsr: u32;
        // SAFETY: reads CPSR and masks IRQ and FIQ; Drop restores the previous mask.
        unsafe { core::arch::asm!("mrs {0}, cpsr", "cpsid if", out(reg) cpsr) };
        Self(cpsr)
    }
}

impl Drop for Masked {
    fn drop(&mut self) {
        // SAFETY: writes back the control field read in `new`: the same mode, the previous I and F bits.
        unsafe { core::arch::asm!("msr cpsr_c, {0}", in(reg) self.0) };
    }
}
