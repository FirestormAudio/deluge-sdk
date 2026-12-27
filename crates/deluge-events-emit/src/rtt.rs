//! The RTT control block, in SEGGER's layout, which a J-Link finds by its id: up 0 carries the event frames, up 1
//! text (the HAL's fault reports, the app's own lines), down 0 what the host sends (level commands, and whatever else
//! the app reads there). The emitter owns every buffer's offsets, so its writer and its drains share one ring.
//!
//! The app sizes the buffers with [`rtt_init!`](crate::rtt_init), which places the block and its buffers in
//! `.rtt_buffer` (rza1-rt's uncached RTT region, zeroed at reset) and binds them here.

use core::ffi::CStr;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

/// Up buffers: 0 frames, 1 text.
pub const UP: usize = 2;
/// Down buffers: 0 the host's input.
pub const DOWN: usize = 1;
/// The up buffer that carries frames.
pub const EVENTS: usize = 0;
/// The up buffer that carries text.
pub const TEXT: usize = 1;
/// The down buffer the host writes.
pub const INPUT: usize = 0;

/// One RTT buffer's descriptor: `write` is the writer's offset, `read` the reader's.
#[repr(C)]
pub struct Buffer {
    name: AtomicPtr<u8>,
    buffer: AtomicPtr<u8>,
    size: AtomicUsize,
    pub write: AtomicUsize,
    pub read: AtomicUsize,
    flags: AtomicUsize,
}

/// SEGGER's control block, with UP up and DOWN down buffers.
#[repr(C)]
pub struct ControlBlock {
    id: [u8; 16],
    max_up: u32,
    max_down: u32,
    pub up: [Buffer; UP],
    pub down: [Buffer; DOWN],
}

/// The id a probe searches for, written last so it never finds a half-built block.
const ID: &[u8; 16] = b"SEGGER RTT\0\0\0\0\0\0";

impl Buffer {
    /// An empty descriptor, as the zeroed block holds before `init`.
    pub const fn empty() -> Self {
        Self {
            name: AtomicPtr::new(core::ptr::null_mut()),
            buffer: AtomicPtr::new(core::ptr::null_mut()),
            size: AtomicUsize::new(0),
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            flags: AtomicUsize::new(0),
        }
    }

    /// Points the descriptor at @p mem, empty, named @p name.
    fn set(&self, name: &'static CStr, mem: *mut u8, size: usize) {
        self.name
            .store(name.as_ptr().cast_mut().cast(), Ordering::Relaxed);
        self.buffer.store(mem, Ordering::Relaxed);
        self.size.store(size, Ordering::Relaxed);
        self.write.store(0, Ordering::Relaxed);
        self.read.store(0, Ordering::Relaxed);
        // 0: SEGGER's mode "skip a write that does not fit", which is what this writer does; a probe reads it.
        self.flags.store(0, Ordering::Relaxed);
    }

    /// The buffer's memory and size, as set at `init`; None before.
    fn memory(&self) -> Option<(*mut u8, usize)> {
        let (buffer, size) = (
            self.buffer.load(Ordering::Relaxed),
            self.size.load(Ordering::Relaxed),
        );
        (!buffer.is_null() && size > 1).then_some((buffer, size))
    }

    /// Bytes free for the writer, from @p write; one slot stays empty so a full ring differs from an empty one. The
    /// probe writes the read offset: one past the buffer frees nothing.
    fn free(&self, size: usize, write: usize) -> usize {
        let read = self.read.load(Ordering::Acquire);
        if read >= size {
            0
        } else if read > write {
            read - write - 1
        } else {
            size - (write - read) - 1
        }
    }

    /// Writes @p bytes whole, wrapping at the end, or nothing; whether it wrote. One writer at a time: the caller
    /// masks interrupts around it.
    pub fn write_whole(&self, bytes: &[u8]) -> bool {
        let Some((buffer, size)) = self.memory() else {
            return false;
        };
        let mut w = self.write.load(Ordering::Relaxed);
        if w >= size || bytes.len() > self.free(size, w) {
            return false;
        }
        // At most two runs: to the end, then from the start. Compare and subtract: the A9 has no integer divider.
        let first = bytes.len().min(size - w);
        // SAFETY: both runs lie inside the buffer's `size` bytes, which the block owns.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.add(w), first);
            core::ptr::copy_nonoverlapping(bytes[first..].as_ptr(), buffer, bytes.len() - first);
        }
        w += bytes.len();
        if w >= size {
            w -= size;
        }
        self.write.store(w, Ordering::Release);
        true
    }

    /// Writes as much of @p bytes as fits; the bytes written.
    pub fn write_some(&self, bytes: &[u8]) -> usize {
        let Some((_, size)) = self.memory() else {
            return 0;
        };
        let w = self.write.load(Ordering::Relaxed);
        if w >= size {
            return 0;
        }
        let n = bytes.len().min(self.free(size, w));
        if self.write_whole(&bytes[..n]) { n } else { 0 }
    }

    /// Reads what the other side wrote into @p out; the bytes read.
    pub fn read_into(&self, out: &mut [u8]) -> usize {
        let Some((buffer, size)) = self.memory() else {
            return 0;
        };
        let write = self.write.load(Ordering::Acquire);
        let mut r = self.read.load(Ordering::Relaxed);
        if write >= size || r >= size {
            return 0;
        }
        let mut n = 0;
        while r != write && n < out.len() {
            // SAFETY: r < size, inside the buffer the block owns.
            out[n] = unsafe { buffer.add(r).read_volatile() };
            n += 1;
            r = if r + 1 == size { 0 } else { r + 1 };
        }
        self.read.store(r, Ordering::Release);
        n
    }

    /// The buffer's bytes and its offsets, for a drain that frees what it takes; None before `init` or when the
    /// offsets are not this buffer's (a probe or a bug moved them).
    #[cfg_attr(not(all(target_os = "none", feature = "rtt")), allow(dead_code))]
    pub(crate) fn ring(&self) -> Option<(&[u8], usize, usize)> {
        let (buffer, size) = self.memory()?;
        let (write, read) = (
            self.write.load(Ordering::Acquire),
            self.read.load(Ordering::Acquire),
        );
        if write >= size || read >= size {
            return None;
        }
        // SAFETY: the buffer is `size` bytes in the RTT region, which nothing frees.
        Some((
            unsafe { core::slice::from_raw_parts(buffer, size) },
            write,
            read,
        ))
    }
}

impl ControlBlock {
    /// A zeroed block, as `.rtt_buffer` holds it after reset.
    pub const fn empty() -> Self {
        Self {
            id: [0; 16],
            max_up: 0,
            max_down: 0,
            up: [const { Buffer::empty() }; UP],
            down: [const { Buffer::empty() }; DOWN],
        }
    }
}

/// The bound block: null until `rtt_init!` runs.
static BLOCK: AtomicPtr<ControlBlock> = AtomicPtr::new(core::ptr::null_mut());

/// The bound block, once `rtt_init!` has set it up.
pub fn block() -> Option<&'static ControlBlock> {
    // SAFETY: only `bind` stores here, a block that lives for the program.
    unsafe { BLOCK.load(Ordering::Acquire).as_ref() }
}

/// Sets up @p block with its three buffers and binds it. The id goes in last, byte by byte from the end, so a probe
/// scanning memory never matches a block whose descriptors are still being written. `rtt_init!` calls this.
///
/// # Safety
/// @p block and the buffers are statics in `.rtt_buffer`, of the sizes given, and nothing else uses them.
#[doc(hidden)]
pub unsafe fn bind(
    block: *mut ControlBlock,
    events: (*mut u8, usize),
    text: (*mut u8, usize),
    input: (*mut u8, usize),
) {
    // SAFETY: the caller's; the block is not yet bound, so nothing else reads it.
    let b = unsafe { &mut *block };
    b.max_up = UP as u32;
    b.max_down = DOWN as u32;
    b.up[EVENTS].set(c"Events", events.0, events.1);
    b.up[TEXT].set(c"Terminal", text.0, text.1);
    b.down[INPUT].set(c"Input", input.0, input.1);
    // The descriptors reach memory before the id that makes a probe read them (a `dmb` on the device).
    core::sync::atomic::fence(Ordering::SeqCst);
    for i in (0..ID.len()).rev() {
        // SAFETY: inside the block's id; volatile so the bytes land in this order, after the descriptors.
        unsafe { core::ptr::addr_of_mut!(b.id[i]).write_volatile(ID[i]) };
    }
    BLOCK.store(block, Ordering::Release);
}

/// The largest events buffer a J-Link reader keeps whole. J-Link's software reads RTT in 8 KiB pieces, and when more
/// waits than one piece holds, the frame a piece ends inside loses its tail. A ring of this size holds at most one byte
/// less, so every read takes all that waits and ends where the writer's last whole frame does.
pub const JLINK_EVENTS_MAX: usize = 8192;

/// Declares the RTT control block `_SEGGER_RTT` and its buffers in `.rtt_buffer`, sized in bytes, and binds them:
/// `deluge_events_emit::rtt_init!(events: JLINK_EVENTS_MAX, text: 256, input: 32);`. Once, first thing at boot (it
/// only writes the block, so the MMU may be off). The sizes must fit the image's RTT region with the block's 96 bytes;
/// an events buffer a J-Link reads is at most [`JLINK_EVENTS_MAX`].
#[macro_export]
macro_rules! rtt_init {
    (events: $events:expr, text: $text:expr, input: $input:expr $(,)?) => {{
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".rtt_buffer")]
        static mut _SEGGER_RTT: $crate::rtt::ControlBlock = $crate::rtt::ControlBlock::empty();
        #[unsafe(link_section = ".rtt_buffer")]
        static mut EVENTS: [u8; $events] = [0; $events];
        #[unsafe(link_section = ".rtt_buffer")]
        static mut TEXT: [u8; $text] = [0; $text];
        #[unsafe(link_section = ".rtt_buffer")]
        static mut INPUT: [u8; $input] = [0; $input];
        // The HAL's fault dumps write text: up 1, since up 0 carries frames (rza1-rt reads the symbol).
        #[cfg(target_os = "none")]
        mod fault_up {
            ::core::arch::global_asm!(".globl _rza1_rt_fault_up", ".set _rza1_rt_fault_up, 1");
        }
        // SAFETY: the statics above, declared once here and used by nothing else.
        unsafe {
            $crate::rtt::bind(
                &raw mut _SEGGER_RTT,
                ((&raw mut EVENTS).cast(), $events),
                ((&raw mut TEXT).cast(), $text),
                ((&raw mut INPUT).cast(), $input),
            )
        }
    }};
}

/// Writes as much of @p bytes as fits to the text buffer (up 1), unframed; the bytes written. Text written from
/// several contexts at once may interleave.
pub fn write_text(bytes: &[u8]) -> usize {
    block().map_or(0, |b| {
        critical_section::with(|_| b.up[TEXT].write_some(bytes))
    })
}

/// Reads what the host wrote to the input buffer (down 0) into @p out; the bytes read.
pub fn read_input(out: &mut [u8]) -> usize {
    block().map_or(0, |b| {
        critical_section::with(|_| b.down[INPUT].read_into(out))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_is_seggers_layout() {
        let word = core::mem::size_of::<usize>();
        assert_eq!(core::mem::size_of::<Buffer>(), 6 * word);
        assert_eq!(core::mem::offset_of!(ControlBlock, up), 16 + 2 * 4);
        assert_eq!(
            core::mem::offset_of!(ControlBlock, down),
            16 + 2 * 4 + UP * core::mem::size_of::<Buffer>()
        );
        // The fault dumps find a buffer's base, size and offsets at these, on the device's 4-byte words.
        if word == 4 {
            assert_eq!(
                core::mem::offset_of!(ControlBlock, up) + core::mem::offset_of!(Buffer, buffer),
                0x1c
            );
            assert_eq!(
                core::mem::offset_of!(ControlBlock, up) + core::mem::offset_of!(Buffer, write),
                0x24
            );
            assert_eq!(core::mem::size_of::<ControlBlock>(), 96);
        }
    }

    fn buffer(size: usize) -> (&'static Buffer, &'static mut [u8]) {
        let mem: &'static mut [u8] = Box::leak(vec![0u8; size].into_boxed_slice());
        let b: &'static Buffer = Box::leak(Box::new(Buffer::empty()));
        b.set(c"t", mem.as_mut_ptr(), size);
        (b, mem)
    }

    #[test]
    fn a_write_goes_in_whole_or_not_at_all_and_wraps() {
        let (b, mem) = buffer(8);
        assert!(b.write_whole(&[1, 2, 3, 4, 5]));
        assert!(
            !b.write_whole(&[6, 7, 8]),
            "only two bytes free: one slot always stays empty"
        );
        b.read.store(5, Ordering::Release);
        assert!(b.write_whole(&[6, 7, 8, 9]));
        assert_eq!(b.write.load(Ordering::Acquire), 1);
        assert_eq!(mem, &[9, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn a_read_offset_past_the_buffer_frees_nothing() {
        let (b, mem) = buffer(8);
        b.write.store(2, Ordering::Relaxed);
        b.read.store(1000, Ordering::Relaxed);
        assert!(!b.write_whole(&[1; 3]));
        assert_eq!(b.write_some(&[1; 2000]), 0);
        assert_eq!(mem, &[0; 8]);
    }

    #[test]
    fn some_text_goes_in_up_to_the_room_left() {
        let (b, _) = buffer(8);
        assert_eq!(b.write_some(b"hello world"), 7);
        assert_eq!(b.write_some(b"x"), 0);
    }

    #[test]
    fn what_the_host_wrote_reads_out_once_and_across_the_wrap() {
        let (b, mem) = buffer(4);
        mem.copy_from_slice(b"cdab");
        b.read.store(2, Ordering::Relaxed);
        b.write.store(1, Ordering::Relaxed);
        let mut out = [0u8; 8];
        assert_eq!(b.read_into(&mut out), 3);
        assert_eq!(&out[..3], b"abc");
        assert_eq!(b.read_into(&mut out), 0);
    }

    #[test]
    fn an_unbound_buffer_takes_and_gives_nothing() {
        let b = Buffer::empty();
        assert!(!b.write_whole(b"x"));
        assert_eq!(b.read_into(&mut [0; 4]), 0);
        assert!(b.ring().is_none());
    }

    #[test]
    fn binding_writes_the_descriptors_and_the_id() {
        let block: &'static mut ControlBlock = Box::leak(Box::new(ControlBlock::empty()));
        let mut mem = [vec![0u8; 64], vec![0u8; 16], vec![0u8; 8]];
        let [e, t, i] = &mut mem;
        // SAFETY: the block and buffers are this test's own.
        unsafe {
            bind(
                block,
                (e.as_mut_ptr(), 64),
                (t.as_mut_ptr(), 16),
                (i.as_mut_ptr(), 8),
            )
        };
        let b = super::block().unwrap();
        assert_eq!(&b.id, ID);
        assert_eq!((b.max_up, b.max_down), (2, 1));
        assert_eq!(b.up[EVENTS].memory(), Some((e.as_mut_ptr(), 64)));
        assert_eq!(b.down[INPUT].memory(), Some((i.as_mut_ptr(), 8)));
        BLOCK.store(core::ptr::null_mut(), Ordering::Release);
    }
}
