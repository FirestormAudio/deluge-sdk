//! USB-MIDI 1.0 event packets, passed through whole.
//!
//! The byte API in `usb_classes::midi` decodes received
//! packets into 3-byte messages and re-packetises a raw byte stream on the way
//! out, which suits apps that think in MIDI messages but cannot carry SysEx or
//! virtual cable numbers. A consumer that already speaks USB-MIDI 1.0 event
//! packets (CIN/cable header + 3 bytes, USB MIDI 1.0 §4) selects packet mode
//! with [`use_packets`] once at startup; from then on every packet the host
//! sends — all Code Index Numbers, SysEx included, cable number preserved —
//! lands in the packet RX queue byte for byte, and packets the consumer queues
//! are written to the host unchanged.
//!
//! The module has two sides. The consumer side
//! ([`try_recv_packet_from_host`], [`try_send_packet_to_host`],
//! [`tx_packet_free`], [`tx_packet_pending`]) is what an app calls. The
//! transport side ([`route_rx_packet`], [`deliver_packet_from_host`],
//! [`next_packet_to_host`], [`drain_packets_to_host`]) is what the USB class's endpoint tasks call;
//! it is not tied to the USB driver, so it builds and is tested off-target.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;

/// One USB-MIDI 1.0 event packet: `[cable << 4 | CIN, midi0, midi1, midi2]`.
pub type Packet = [u8; 4];

/// A packet received from the host and the low 32 bits of the Embassy tick its transfer's read
/// completed at: every packet of one transfer carries the same tick. 32 bits keep the queue small;
/// a reader differences the tick against the clock's own low 32 bits, which spans over an hour at
/// a 1 MHz tick.
pub type StampedPacket = (Packet, u32);

/// Packets in one full-speed 64-byte bulk transfer. A high-speed transfer carries up to 128 (512 bytes).
pub const PACKETS_PER_TRANSFER: usize = 64 / 4;

/// Depth of the host → device packet queue: four full-speed bulk transfers, so a SysEx burst survives a few consumer
/// polls without the RX task stalling the host. A high-speed transfer can be twice the queue; the RX task then waits
/// for room, which holds the host off, and loses nothing.
pub const RX_PACKET_CAPACITY: usize = 4 * PACKETS_PER_TRANSFER;

/// Depth of the device → host packet queue. A consumer that checks
/// [`tx_packet_free`] before a long SysEx needs room for the whole message;
/// 1024 packets (4 KiB) holds ~3 KiB of SysEx payload.
pub const TX_PACKET_CAPACITY: usize = 1024;

/// One USB-MIDI device's packet queues and mode: what each consumer and transport function works
/// on. A firmware with more than one USB-MIDI device keeps one per device (a `static`); the free
/// functions in this module work on [`DEFAULT`].
pub struct PacketQueues {
    /// Packets received from the host, in packet mode, with their transfer's tick.
    rx: Channel<CriticalSectionRawMutex, StampedPacket, RX_PACKET_CAPACITY>,
    /// Packets queued for transmission to the host, in packet mode.
    tx: Channel<CriticalSectionRawMutex, Packet, TX_PACKET_CAPACITY>,
    /// `true` once a consumer has selected packet mode.
    mode: AtomicBool,
}

/// The queues the module's free functions use: the single USB-MIDI device's.
pub static DEFAULT: PacketQueues = PacketQueues::new();

impl Default for PacketQueues {
    fn default() -> Self {
        Self::new()
    }
}

impl PacketQueues {
    /// Empty queues, byte mode.
    pub const fn new() -> Self {
        Self {
            rx: Channel::new(),
            tx: Channel::new(),
            mode: AtomicBool::new(false),
        }
    }

    /// As [`use_packets`], for these queues.
    #[inline]
    pub fn use_packets(&self) {
        self.mode.store(true, Ordering::Release);
    }

    /// As [`packets_enabled`].
    #[inline]
    pub fn packets_enabled(&self) -> bool {
        self.mode.load(Ordering::Acquire)
    }

    /// As [`try_recv_packet_from_host`].
    #[inline]
    pub fn try_recv_packet_from_host(&self) -> Option<Packet> {
        self.try_recv_stamped_packet_from_host()
            .map(|(packet, _)| packet)
    }

    /// As [`try_recv_stamped_packet_from_host`].
    #[inline]
    pub fn try_recv_stamped_packet_from_host(&self) -> Option<StampedPacket> {
        self.rx.try_receive().ok()
    }

    /// As [`try_send_packet_to_host`].
    #[inline]
    pub fn try_send_packet_to_host(&self, packet: Packet) -> bool {
        self.tx.try_send(packet).is_ok()
    }

    /// As [`tx_packet_free`].
    #[inline]
    pub fn tx_packet_free(&self) -> usize {
        self.tx.free_capacity()
    }

    /// As [`tx_packet_pending`].
    #[inline]
    pub fn tx_packet_pending(&self) -> usize {
        self.tx.len()
    }

    /// As [`deliver_packet_from_host`].
    pub async fn deliver_packet_from_host(&self, packet: Packet, ticks: u32) {
        self.rx.send((packet, ticks)).await;
    }

    /// As [`next_packet_to_host`].
    pub async fn next_packet_to_host(&self) -> Packet {
        self.tx.receive().await
    }

    /// As [`drain_packets_to_host`].
    pub fn drain_packets_to_host(&self, buf: &mut [u8]) -> usize {
        let mut n = 0;
        while buf.len() - n >= 4 {
            let Ok(packet) = self.tx.try_receive() else {
                break;
            };
            buf[n..n + 4].copy_from_slice(&packet);
            n += 4;
        }
        n
    }

    /// Empty both queues, keeping the mode: for a session that ended, so nothing queued for one
    /// host reaches the next.
    pub fn clear(&self) {
        self.rx.clear();
        self.tx.clear();
    }
}

// ============================================================================
// Consumer side
// ============================================================================

/// Select packet mode: route every MIDI 1.0 packet through the packet queues
/// instead of the byte API.
///
/// Call once at startup, before the MIDI endpoint tasks run. The selection is
/// permanent: the byte API's queues receive nothing afterwards.
#[inline]
pub fn use_packets() {
    DEFAULT.use_packets();
}

/// Returns `true` once [`use_packets`] has selected packet mode.
#[inline]
pub fn packets_enabled() -> bool {
    DEFAULT.packets_enabled()
}

/// Try to receive the next USB-MIDI 1.0 event packet from the host, exactly
/// as it arrived on the wire.
/// Only meaningful in packet mode and when `!midi2_active()`.
#[inline]
pub fn try_recv_packet_from_host() -> Option<Packet> {
    DEFAULT.try_recv_packet_from_host()
}

/// As [`try_recv_packet_from_host`], with the Embassy tick the packet's transfer was read at.
#[inline]
pub fn try_recv_stamped_packet_from_host() -> Option<StampedPacket> {
    DEFAULT.try_recv_stamped_packet_from_host()
}

/// Queue one USB-MIDI 1.0 event packet for transmission to the host, unchanged.
/// Returns `true` if queued, `false` if the queue is full.
/// Only meaningful in packet mode and when `!midi2_active()`.
#[inline]
pub fn try_send_packet_to_host(packet: Packet) -> bool {
    DEFAULT.try_send_packet_to_host(packet)
}

/// Free space, in packets, in the host-bound packet queue.
#[inline]
pub fn tx_packet_free() -> usize {
    DEFAULT.tx_packet_free()
}

/// Packets queued for transmission to the host but not yet on the wire.
#[inline]
pub fn tx_packet_pending() -> usize {
    DEFAULT.tx_packet_pending()
}

// ============================================================================
// Transport side
// ============================================================================

/// Where the RX task sends one received packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxRoute {
    /// Packet mode: the packet itself, for the packet queue.
    Packet(Packet),
    /// Byte mode: the decoded message, zero-padded to 3 bytes, for the byte
    /// API's message queue.
    Message([u8; 3]),
    /// Byte mode: a packet the byte API cannot represent (see
    /// [`route_rx_packet`]).
    Drop,
}

/// Decide where one received packet goes.
///
/// In packet mode every packet passes through untouched; otherwise a packet on
/// cable 0 is decoded to a channel-voice / system message, and any other is
/// dropped (the byte API serves port 0 only).
pub fn route_rx_packet(packet: Packet, packet_mode: bool) -> RxRoute {
    if packet_mode {
        return RxRoute::Packet(packet);
    }
    if packet[0] >> 4 != 0 {
        return RxRoute::Drop;
    }
    match parse_usb_midi_packet(packet) {
        Some(msg) => RxRoute::Message(msg),
        None => RxRoute::Drop,
    }
}

/// Decode a USB-MIDI 1.0 event packet into a zero-padded 3-byte MIDI message.
/// `None` for SysEx start/continue (CIN 0x4), 3-byte SysEx end (CIN 0x7) and
/// reserved / cable-event CINs; the 1- and 2-byte end CINs share their layout
/// with system-common messages and decode as those.
pub(crate) fn parse_usb_midi_packet(packet: Packet) -> Option<[u8; 3]> {
    let [header, b1, b2, b3] = packet;
    match header & 0x0F {
        0x03 | 0x08 | 0x09 | 0x0A | 0x0B | 0x0E => Some([b1, b2, b3]),
        0x02 | 0x06 | 0x0C | 0x0D => Some([b1, b2, 0]),
        0x05 | 0x0F => Some([b1, 0, 0]),
        _ => None,
    }
}

/// Split one bulk OUT transfer into its whole packets; a trailing partial
/// packet is ignored.
pub fn packets_in(transfer: &[u8]) -> impl Iterator<Item = Packet> + '_ {
    transfer.as_chunks::<4>().0.iter().copied()
}

/// Queue a packet received from the host, with the Embassy tick its transfer's read completed
/// at, waiting while the queue is full.
///
/// Waiting holds back the next OUT transfer, so the host is flow-controlled
/// (NAKed) instead of losing packets mid-SysEx.
pub async fn deliver_packet_from_host(packet: Packet, ticks: u32) {
    DEFAULT.deliver_packet_from_host(packet, ticks).await;
}

/// Wait for the next packet the consumer queued for the host.
pub async fn next_packet_to_host() -> Packet {
    DEFAULT.next_packet_to_host().await
}

/// Move queued host-bound packets into `buf` without waiting, while a whole
/// packet still fits. Returns the bytes written (a multiple of 4).
///
/// The TX task uses it to fill the rest of a bulk IN transfer behind the
/// packet [`next_packet_to_host`] returned.
pub fn drain_packets_to_host(buf: &mut [u8]) -> usize {
    DEFAULT.drain_packets_to_host(buf)
}

/// Return the number of 32-bit words in a UMP message.
///
/// Based on UMP spec (M2-104-UM) Table 2-1 — Message Type (bits 31–28).
#[inline]
pub fn ump_word_count(first_word: u32) -> usize {
    match (first_word >> 28) as u8 {
        // 32-bit (1 word): Utility, SysRT/SysCommon, MIDI 1.0 CV, reserved 6/7
        0x0..=0x2 | 0x6 | 0x7 => 1,
        // 64-bit (2 words): Sysex7, MIDI 2.0 CV, reserved 8–A
        0x3 | 0x4 | 0x8..=0xA => 2,
        // 96-bit (3 words): reserved B–C
        0xB | 0xC => 3,
        // 128-bit (4 words): Sysex8/MixedData, FlexData, reserved E, UMP Stream
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn byte_mode_serves_cable_0_only() {
        assert_eq!(
            route_rx_packet([0x09, 0x90, 60, 100], false),
            RxRoute::Message([0x90, 60, 100])
        );
        assert_eq!(route_rx_packet([0x19, 0x90, 60, 100], false), RxRoute::Drop);
        assert_eq!(
            route_rx_packet([0x19, 0x90, 60, 100], true),
            RxRoute::Packet([0x19, 0x90, 60, 100])
        );
    }
    use std::vec::Vec;

    #[test]
    fn ump_word_counts_match_the_message_type_table() {
        // UMP spec (M2-104-UM) message type sizes, in 32-bit words.
        let words = [1, 1, 1, 2, 2, 4, 1, 1, 2, 2, 2, 3, 3, 4, 4, 4];
        for (mt, &want) in words.iter().enumerate() {
            let first = (mt as u32) << 28;
            assert_eq!(super::ump_word_count(first), want, "message type {mt:#X}");
        }
    }

    /// `F0 00 21 7B 01 02 03 F7` as a USB-MIDI SysEx stream on cable 2:
    /// start/continue (CIN 4) packets, then a 2-byte end (CIN 6).
    const SYSEX_CABLE2: [Packet; 3] = [
        [0x24, 0xF0, 0x00, 0x21],
        [0x24, 0x7B, 0x01, 0x02],
        [0x26, 0x03, 0xF7, 0x00],
    ];

    #[test]
    fn packet_mode_passes_every_packet_through_unchanged() {
        let ends = [
            [0x05, 0xF7, 0x00, 0x00], // 1-byte SysEx end
            [0x06, 0x7F, 0xF7, 0x00], // 2-byte SysEx end
            [0x07, 0x01, 0x02, 0xF7], // 3-byte SysEx end
        ];
        let note_on = [0x19, 0x91, 0x3C, 0x64]; // cable 1, channel 2
        let mut stream = Vec::from(SYSEX_CABLE2);
        stream.extend_from_slice(&ends);
        stream.push(note_on);
        for packet in stream {
            assert_eq!(route_rx_packet(packet, true), RxRoute::Packet(packet));
        }
    }

    #[test]
    fn byte_mode_decodes_voice_messages_and_drops_sysex() {
        assert_eq!(
            route_rx_packet([0x09, 0x90, 0x3C, 0x64], false),
            RxRoute::Message([0x90, 0x3C, 0x64])
        );
        assert_eq!(
            route_rx_packet([0x0C, 0xC0, 0x05, 0x00], false),
            RxRoute::Message([0xC0, 0x05, 0x00])
        );
        for packet in [SYSEX_CABLE2[0], SYSEX_CABLE2[1], [0x07, 0x01, 0x02, 0xF7]] {
            assert_eq!(route_rx_packet(packet, false), RxRoute::Drop);
        }
    }

    #[test]
    fn a_transfer_splits_into_whole_packets_byte_identically() {
        let mut transfer = Vec::new();
        for p in SYSEX_CABLE2 {
            transfer.extend_from_slice(&p);
        }
        transfer.extend_from_slice(&[0x09, 0x90, 0x3C, 0x64]);
        transfer.extend_from_slice(&[0x0B, 0xB0]); // a trailing partial packet
        let packets: Vec<Packet> = packets_in(&transfer).collect();
        assert_eq!(
            packets,
            [
                SYSEX_CABLE2[0],
                SYSEX_CABLE2[1],
                SYSEX_CABLE2[2],
                [0x09, 0x90, 0x3C, 0x64]
            ]
        );
    }

    /// Tests touching [`DEFAULT`] (process-wide) take this.
    fn default_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn two_instances_do_not_share_packets() {
        static A: PacketQueues = PacketQueues::new();
        static B: PacketQueues = PacketQueues::new();
        embassy_futures::block_on(A.deliver_packet_from_host(SYSEX_CABLE2[0], 0));
        assert_eq!(B.try_recv_packet_from_host(), None);
        assert_eq!(A.try_recv_packet_from_host(), Some(SYSEX_CABLE2[0]));
        assert!(B.try_send_packet_to_host(SYSEX_CABLE2[1]));
        assert_eq!(A.tx_packet_pending(), 0);
        let mut buf = [0u8; 4];
        assert_eq!(A.drain_packets_to_host(&mut buf), 0);
        assert_eq!(B.drain_packets_to_host(&mut buf), 4);
        assert_eq!(buf, SYSEX_CABLE2[1]);
    }

    #[test]
    fn a_delivered_packet_keeps_its_transfer_tick() {
        static Q: PacketQueues = PacketQueues::new();
        Q.use_packets();
        embassy_futures::block_on(Q.deliver_packet_from_host([0x09, 0x90, 0x3C, 0x64], 1_234));
        embassy_futures::block_on(Q.deliver_packet_from_host([0x08, 0x80, 0x3C, 0x00], 1_234));
        assert_eq!(
            Q.try_recv_stamped_packet_from_host(),
            Some(([0x09, 0x90, 0x3C, 0x64], 1_234))
        );
        assert_eq!(
            Q.try_recv_packet_from_host(),
            Some([0x08, 0x80, 0x3C, 0x00])
        );
        assert_eq!(Q.try_recv_stamped_packet_from_host(), None);
    }

    #[test]
    fn clear_empties_both_queues() {
        static Q: PacketQueues = PacketQueues::new();
        Q.use_packets();
        embassy_futures::block_on(Q.deliver_packet_from_host(SYSEX_CABLE2[0], 0));
        assert!(Q.try_send_packet_to_host(SYSEX_CABLE2[1]));
        Q.clear();
        assert_eq!(Q.try_recv_packet_from_host(), None);
        assert_eq!(Q.tx_packet_pending(), 0);
        assert!(Q.packets_enabled(), "the mode is kept");
    }

    #[test]
    fn the_free_functions_use_the_default_queues() {
        let _g = default_lock();
        assert!(try_send_packet_to_host(SYSEX_CABLE2[0]));
        assert_eq!(DEFAULT.tx_packet_pending(), 1);
        let mut buf = [0u8; 4];
        assert_eq!(DEFAULT.drain_packets_to_host(&mut buf), 4);
        assert_eq!(buf, SYSEX_CABLE2[0]);
    }

    #[test]
    fn queues_carry_packets_unchanged_in_both_directions() {
        let _g = default_lock();
        // Host → device: what the RX task delivers is what the consumer reads.
        let note_on = [0x09, 0x90, 0x3C, 0x64];
        for p in SYSEX_CABLE2.iter().chain([&note_on]) {
            embassy_futures::block_on(DEFAULT.deliver_packet_from_host(*p, 0));
        }
        let received: Vec<Packet> = core::iter::from_fn(try_recv_packet_from_host).collect();
        assert_eq!(
            received,
            [SYSEX_CABLE2[0], SYSEX_CABLE2[1], SYSEX_CABLE2[2], note_on]
        );

        // Device → host: what the consumer queues is what the TX task writes.
        assert_eq!(tx_packet_free(), TX_PACKET_CAPACITY);
        for p in SYSEX_CABLE2 {
            assert!(try_send_packet_to_host(p));
        }
        assert_eq!(tx_packet_pending(), 3);
        assert_eq!(tx_packet_free(), TX_PACKET_CAPACITY - 3);
        let first = embassy_futures::block_on(next_packet_to_host());
        assert_eq!(first, SYSEX_CABLE2[0]);
        // Room for one packet and a half: only the whole packet moves.
        let mut buf = [0u8; 6];
        assert_eq!(drain_packets_to_host(&mut buf), 4);
        assert_eq!(buf[..4], SYSEX_CABLE2[1]);
        let mut buf = [0u8; 64];
        assert_eq!(drain_packets_to_host(&mut buf), 4);
        assert_eq!(buf[..4], SYSEX_CABLE2[2]);
        assert_eq!(drain_packets_to_host(&mut buf), 0);
        assert_eq!(tx_packet_pending(), 0);
    }
}
