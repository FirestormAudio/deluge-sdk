//! The loader's [`Ram`]: physical memory, through the MMU's identity map.

use deluge_loader::place::Ram;

/// SDRAM and the staging window, written through the cached identity map. The launch cleans
/// the caches before the trampoline runs ([`super::launcher`]).
pub struct PhysRam(());

impl PhysRam {
    /// # Safety
    /// Only placement may write the ranges it routes: nothing else the loader runs may live in
    /// SDRAM app space or the staging window while a placement is under way.
    pub unsafe fn new() -> Self {
        Self(())
    }
}

impl Ram for PhysRam {
    fn window(&mut self, addr: u32, len: u32) -> &mut [u8] {
        // SAFETY: placement only asks for ranges `place_segment` routed into SDRAM app space or
        // the staging window, which `new`'s caller keeps free for it.
        unsafe { core::slice::from_raw_parts_mut(addr as usize as *mut u8, len as usize) }
    }
}
