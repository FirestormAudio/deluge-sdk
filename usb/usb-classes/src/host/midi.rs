//! USB **host**-side MIDI 1.0 class driver.
//!
//! Matches class-compliant USB-MIDI 1.0 devices (Audio class, MIDIStreaming
//! subclass, alt setting 0) and exchanges 4-byte USB-MIDI event packets over
//! bulk endpoints.
//!
//! MIDI 2.0 / UMP is **not** supported here — see the device-side
//! `usb_classes::midi` (feature `device-midi`) for that.

use embassy_usb_driver::host::{HostError, PipeError, SplitInfo, UsbHostAllocator, UsbPipe, pipe};
use embassy_usb_driver::{Direction, EndpointType};
use embassy_usb_host::descriptor::{ConfigurationDescriptor, EndpointDescriptor};

/// USB Audio class code (USB-MIDI lives under the Audio class).
const USB_CLASS_AUDIO: u8 = 0x01;
/// MIDIStreaming subclass code.
const USB_SUBCLASS_MIDI_STREAMING: u8 = 0x03;

/// Class-specific interface descriptor type (USB-MIDI 1.0 §6.1.2).
const CS_INTERFACE: u8 = 0x24;
/// Class-specific endpoint descriptor type (USB-MIDI 1.0 §6.2.2).
const CS_ENDPOINT: u8 = 0x25;
/// Standard endpoint descriptor type.
const ENDPOINT: u8 = 0x05;
/// MIDI IN jack descriptor subtype.
const MIDI_IN_JACK: u8 = 0x02;
/// MIDI OUT jack descriptor subtype.
const MIDI_OUT_JACK: u8 = 0x03;
/// MS_GENERAL endpoint descriptor subtype.
const MS_GENERAL: u8 = 0x01;
/// The jacks remembered while naming cables: an embedded and an external jack for each of 16
/// cables each way. A device declaring more leaves the rest unnamed.
const MAX_JACKS: usize = 4 * MAX_CABLES;

/// The most cables one endpoint carries: a USB-MIDI 1.0 cable number is 4 bits.
pub const MAX_CABLES: usize = 16;

/// One direction's cables, as the Deluge sees them: `from_device` the device's IN endpoint (what it
/// sends), `to_device` its OUT endpoint.
///
/// An endpoint counts its class-specific descriptor's embedded jacks, clamped to [`MAX_CABLES`]; an
/// endpoint without that descriptor, or naming no jacks, still carries cable 0, so counts 1. A
/// missing endpoint counts 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MidiCables {
    pub from_device: u8,
    pub to_device: u8,
    /// Per cable, the string index naming it (0: none): the OUT endpoint's embedded jack's `iJack`
    /// for a cable the device receives on, else the IN endpoint's.
    pub name_index: [u8; MAX_CABLES],
}

/// A matched MIDIStreaming interface and its bulk endpoints.
///
/// At least one of `ep_in` / `ep_out` is always `Some` — a MIDIStreaming
/// interface with no bulk endpoints is unusable and does not match.
#[derive(Clone, Copy, Debug)]
pub struct MidiInterface {
    /// `bInterfaceNumber` of the MIDIStreaming interface.
    pub interface_number: u8,
    /// Bulk IN endpoint (device → host). `None` for a sink-only device.
    pub ep_in: Option<EndpointDescriptor>,
    /// Bulk OUT endpoint (host → device). `None` for a source-only device.
    pub ep_out: Option<EndpointDescriptor>,
    /// The cables each way and their names' string indices.
    pub cables: MidiCables,
}

/// One endpoint's embedded jacks, in cable order, from its class-specific descriptor.
#[derive(Clone, Copy, Default)]
struct EmbeddedJacks {
    /// Whether the endpoint has a class-specific descriptor.
    described: bool,
    count: u8,
    ids: [u8; MAX_CABLES],
}

impl EmbeddedJacks {
    /// The cables an endpoint that is `present` carries.
    fn cables(&self, present: bool) -> u8 {
        match (present, self.described) {
            (false, _) => 0,
            (true, false) => 1,
            (true, true) => self.count.max(1),
        }
    }
}

/// The cables of the MIDIStreaming interface whose raw descriptors are `descriptors`, given which of
/// its bulk endpoints are the chosen IN and OUT (`chosen_in`, `chosen_out` addresses).
fn cables_from<'a>(
    descriptors: impl Iterator<Item = (usize, &'a [u8])>,
    chosen_in: Option<u8>,
    chosen_out: Option<u8>,
) -> MidiCables {
    // Each jack's id and name, as declared.
    let mut jacks = heapless::Vec::<(u8, u8), MAX_JACKS>::new();
    let mut from_device = EmbeddedJacks::default();
    let mut to_device = EmbeddedJacks::default();
    // The chosen endpoint the next class-specific endpoint descriptor belongs to.
    let mut current: Option<Direction> = None;
    for (_, d) in descriptors {
        match (d.get(1).copied(), d.get(2).copied()) {
            (Some(CS_INTERFACE), Some(MIDI_IN_JACK)) if d.len() >= 6 => {
                let _ = jacks.push((d[4], d[5]));
            }
            (Some(CS_INTERFACE), Some(MIDI_OUT_JACK)) if d.len() >= 7 => {
                let _ = jacks.push((d[4], d[d.len() - 1]));
            }
            (Some(ENDPOINT), _) if d.len() >= 3 => {
                current = match Some(d[2]) {
                    a if a == chosen_in => Some(Direction::In),
                    a if a == chosen_out => Some(Direction::Out),
                    _ => None,
                };
            }
            (Some(CS_ENDPOINT), Some(MS_GENERAL)) if d.len() >= 4 => {
                let target = match current.take() {
                    Some(Direction::In) => &mut from_device,
                    Some(Direction::Out) => &mut to_device,
                    None => continue,
                };
                let listed = &d[4..];
                let count = usize::from(d[3]).min(listed.len()).min(MAX_CABLES);
                target.described = true;
                target.count = count as u8;
                target.ids[..count].copy_from_slice(&listed[..count]);
            }
            _ => {}
        }
    }

    let name_of = |id: u8| {
        jacks
            .iter()
            .find(|(jack, _)| *jack == id)
            .map_or(0, |(_, name)| *name)
    };
    let mut name_index = [0; MAX_CABLES];
    for (cable, name) in name_index.iter_mut().enumerate() {
        let from = |e: &EmbeddedJacks| {
            (cable < usize::from(e.count))
                .then(|| name_of(e.ids[cable]))
                .unwrap_or(0)
        };
        *name = match from(&to_device) {
            0 => from(&from_device),
            n => n,
        };
    }
    MidiCables {
        from_device: from_device.cables(chosen_in.is_some()),
        to_device: to_device.cables(chosen_out.is_some()),
        name_index,
    }
}

/// Find the first usable MIDIStreaming interface in `cfg`.
///
/// Matches on the *interface* class/subclass rather than the device class, so
/// composite devices (e.g. an audio interface with a MIDI port) are handled.
/// Returns `None` if there is no MIDIStreaming interface, or if it declares no
/// bulk endpoints.
pub fn find_midi_interface(cfg: &ConfigurationDescriptor<'_>) -> Option<MidiInterface> {
    for iface in cfg.iter_interface() {
        if iface.interface_class != USB_CLASS_AUDIO
            || iface.interface_subclass != USB_SUBCLASS_MIDI_STREAMING
        {
            continue;
        }

        let mut ep_in = None;
        let mut ep_out = None;
        for ep in iface.iter_endpoints() {
            if ep.ep_type() != EndpointType::Bulk {
                continue;
            }
            match ep.ep_dir() {
                Direction::In if ep_in.is_none() => ep_in = Some(ep),
                Direction::Out if ep_out.is_none() => ep_out = Some(ep),
                _ => {}
            }
        }

        if ep_in.is_some() || ep_out.is_some() {
            return Some(MidiInterface {
                interface_number: iface.interface_number,
                ep_in,
                ep_out,
                cables: cables_from(
                    iface.iter_descriptors(),
                    ep_in.map(|e| e.endpoint_address),
                    ep_out.map(|e| e.endpoint_address),
                ),
            });
        }
    }
    None
}

/// Split a bulk IN buffer into 4-byte USB-MIDI event packets.
///
/// USB-MIDI 1.0 (§4) frames every event as 4 bytes: byte 0 is
/// `(cable_number << 4) | code_index_number`, bytes 1-3 are the MIDI data.
/// Devices zero-pad the remainder of the buffer; CIN 0 is reserved, so a zero
/// header byte marks padding rather than an event.
///
/// Packets are yielded verbatim — cable number, CIN, and SysEx framing
/// (CIN 0x4-0x7) are all preserved for the caller to interpret.
pub fn decode_packets(buf: &[u8]) -> impl Iterator<Item = [u8; 4]> + '_ {
    buf.chunks_exact(4)
        .filter(|c| c[0] != 0)
        .map(|c| [c[0], c[1], c[2], c[3]])
}

/// Maximum bytes read from a bulk IN endpoint in one transfer.
///
/// 64 bytes = 16 USB-MIDI event packets, and matches the full-speed bulk MPS.
const RX_BUF_LEN: usize = 64;

/// Errors from the host MIDI class driver.
#[derive(Debug)]
pub enum MidiError {
    /// The device has no usable MIDIStreaming interface.
    NoMidiInterface,
    /// A required pipe could not be allocated (the device ceiling).
    NoPipe(HostError),
    /// A transfer failed.
    Transfer(PipeError),
    /// The operation is not supported by this device (e.g. TX on a
    /// source-only controller).
    NotSupported,
}

impl From<PipeError> for MidiError {
    fn from(e: PipeError) -> Self {
        Self::Transfer(e)
    }
}

/// A hosted USB MIDI 1.0 device.
///
/// Generic over the allocator so it can be unit-tested against a mock — see
/// `super::mock`.
pub struct MidiHost<'d, A: UsbHostAllocator<'d>> {
    ep_in: Option<A::Pipe<pipe::Bulk, pipe::In>>,
    ep_out: Option<A::Pipe<pipe::Bulk, pipe::Out>>,
    _p: core::marker::PhantomData<&'d ()>,
}

impl<'d, A: UsbHostAllocator<'d>> MidiHost<'d, A> {
    /// Claim pipes for an enumerated device's MIDIStreaming interface.
    ///
    /// Claims whichever directions the device declares. A sink-only synth
    /// (bulk OUT only) and a source-only controller (bulk IN only) are both
    /// supported. Fails only if there is no MIDIStreaming interface, or if a
    /// declared endpoint's pipe cannot be allocated.
    ///
    /// MIDI 1.0 devices use alt setting 0, so no `SET_INTERFACE` is issued.
    pub fn try_register(
        alloc: &A,
        addr: u8,
        split: Option<SplitInfo>,
        cfg: &ConfigurationDescriptor<'_>,
    ) -> Result<Self, MidiError> {
        let iface = find_midi_interface(cfg).ok_or(MidiError::NoMidiInterface)?;

        let ep_in = match iface.ep_in {
            Some(ep) => Some(
                alloc
                    .alloc_pipe::<pipe::Bulk, pipe::In>(addr, &ep.into(), split)
                    .map_err(MidiError::NoPipe)?,
            ),
            None => None,
        };
        let ep_out = match iface.ep_out {
            Some(ep) => Some(
                alloc
                    .alloc_pipe::<pipe::Bulk, pipe::Out>(addr, &ep.into(), split)
                    .map_err(MidiError::NoPipe)?,
            ),
            None => None,
        };

        Ok(Self {
            ep_in,
            ep_out,
            _p: core::marker::PhantomData,
        })
    }

    /// True if this device accepts MIDI from the host.
    pub fn can_send(&self) -> bool {
        self.ep_out.is_some()
    }

    /// True if this device sends MIDI to the host.
    pub fn can_receive(&self) -> bool {
        self.ep_in.is_some()
    }

    /// Read up to `out.len()` event packets. Returns how many were decoded.
    ///
    /// Awaits the next bulk IN transfer, so this pends until the device sends
    /// something. Returns [`MidiError::NotSupported`] for a sink-only device.
    pub async fn read(&mut self, out: &mut [[u8; 4]]) -> Result<usize, MidiError> {
        let ep = self.ep_in.as_mut().ok_or(MidiError::NotSupported)?;
        let mut buf = [0u8; RX_BUF_LEN];
        let n = ep.request_in(&mut buf).await?;
        let mut count = 0;
        for pkt in decode_packets(&buf[..n]) {
            if count == out.len() {
                break;
            }
            out[count] = pkt;
            count += 1;
        }
        Ok(count)
    }

    /// Send event packets to the device.
    ///
    /// Returns [`MidiError::NotSupported`] for a source-only device.
    pub async fn write(&mut self, packets: &[[u8; 4]]) -> Result<(), MidiError> {
        let ep = self.ep_out.as_mut().ok_or(MidiError::NotSupported)?;
        let mut buf = [0u8; RX_BUF_LEN];
        let n = packets.len().min(RX_BUF_LEN / 4);
        for (i, p) in packets.iter().take(n).enumerate() {
            buf[i * 4..i * 4 + 4].copy_from_slice(p);
        }
        ep.request_out(&buf[..n * 4], false).await?;
        Ok(())
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use super::*;

    /// Config descriptor: 9-byte config header + supplied body bytes.
    fn cfg_bytes(body: &[u8]) -> heapless::Vec<u8, 256> {
        let total = 9 + body.len();
        let mut v = heapless::Vec::new();
        v.extend_from_slice(&[9, 0x02, total as u8, 0, 1, 1, 0, 0x80, 50])
            .unwrap();
        v.extend_from_slice(body).unwrap();
        v
    }

    /// Audio/MIDIStreaming interface descriptor with `n` endpoints.
    fn ms_iface(n: u8) -> [u8; 9] {
        [9, 0x04, 0, 0, n, 0x01, 0x03, 0, 0]
    }

    /// Bulk endpoint descriptor. `addr` carries the 0x80 IN bit.
    fn bulk_ep(addr: u8) -> [u8; 7] {
        [7, 0x05, addr, 0x02, 64, 0, 0]
    }

    #[test]
    fn matches_bidirectional_device() {
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&ms_iface(2)).unwrap();
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        body.extend_from_slice(&bulk_ep(0x01)).unwrap();
        let raw = cfg_bytes(&body);
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        let m = find_midi_interface(&cfg).expect("should match");
        assert_eq!(m.interface_number, 0);
        assert_eq!(m.ep_in.unwrap().endpoint_address, 0x81);
        assert_eq!(m.ep_out.unwrap().endpoint_address, 0x01);
    }

    #[test]
    fn matches_source_only_controller() {
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&ms_iface(1)).unwrap();
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        let raw = cfg_bytes(&body);
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        let m = find_midi_interface(&cfg).expect("should match");
        assert_eq!(m.ep_in.unwrap().endpoint_address, 0x81);
        assert!(m.ep_out.is_none(), "controller has no OUT endpoint");
    }

    #[test]
    fn matches_sink_only_synth() {
        // A USB synth/sound module only receives MIDI: bulk OUT, no bulk IN.
        // This must match — the Deluge sequences external synths.
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&ms_iface(1)).unwrap();
        body.extend_from_slice(&bulk_ep(0x02)).unwrap();
        let raw = cfg_bytes(&body);
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        let m = find_midi_interface(&cfg).expect("sink-only synth must match");
        assert!(m.ep_in.is_none());
        assert_eq!(m.ep_out.unwrap().endpoint_address, 0x02);
    }

    #[test]
    fn skips_audio_control_interface_and_finds_midi() {
        // Composite device: AudioControl (subclass 0x01) then MIDIStreaming.
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&[9, 0x04, 0, 0, 0, 0x01, 0x01, 0, 0])
            .unwrap();
        let mut ms = ms_iface(1);
        ms[2] = 1; // interface_number = 1
        body.extend_from_slice(&ms).unwrap();
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        let raw = cfg_bytes(&body);
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        let m = find_midi_interface(&cfg).expect("should find the MS interface");
        assert_eq!(m.interface_number, 1);
    }

    #[test]
    fn rejects_non_midi_device() {
        // HID keyboard: class 0x03, nothing to do with MIDI.
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&[9, 0x04, 0, 0, 1, 0x03, 0x01, 1, 0])
            .unwrap();
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        let raw = cfg_bytes(&body);
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        assert!(find_midi_interface(&cfg).is_none());
    }

    #[test]
    fn rejects_midi_interface_with_no_endpoints() {
        let raw = cfg_bytes(&ms_iface(0));
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        assert!(
            find_midi_interface(&cfg).is_none(),
            "no endpoints = unusable"
        );
    }

    // --- cable counts and names ---

    /// Embedded MIDI IN jack `id` named by string `name`.
    fn in_jack(id: u8, name: u8) -> [u8; 6] {
        [6, 0x24, 0x02, 0x01, id, name]
    }

    /// Embedded MIDI OUT jack `id` (one input pin) named by string `name`.
    fn out_jack(id: u8, name: u8) -> [u8; 9] {
        [9, 0x24, 0x03, 0x01, id, 1, 0, 1, name]
    }

    /// Class-specific MS_GENERAL endpoint descriptor naming `jacks`.
    fn cs_endpoint(jacks: &[u8]) -> heapless::Vec<u8, 32> {
        let mut v = heapless::Vec::new();
        v.extend_from_slice(&[4 + jacks.len() as u8, 0x25, 0x01, jacks.len() as u8])
            .unwrap();
        v.extend_from_slice(jacks).unwrap();
        v
    }

    /// A MIDIStreaming interface: its header, `jacks` (raw jack descriptors), then each `(endpoint
    /// address, its embedded jacks)`, the class-specific endpoint left out for `None`.
    fn ms_config(jacks: &[&[u8]], endpoints: &[(u8, Option<&[u8]>)]) -> heapless::Vec<u8, 256> {
        let mut body = heapless::Vec::<u8, 256>::new();
        body.extend_from_slice(&ms_iface(endpoints.len() as u8))
            .unwrap();
        body.extend_from_slice(&[7, 0x24, 0x01, 0x00, 0x01, 0, 0])
            .unwrap();
        for jack in jacks {
            body.extend_from_slice(jack).unwrap();
        }
        for (address, embedded) in endpoints {
            body.extend_from_slice(&bulk_ep(*address)).unwrap();
            if let Some(embedded) = embedded {
                body.extend_from_slice(&cs_endpoint(embedded)).unwrap();
            }
        }
        cfg_bytes(&body)
    }

    fn cables_of(raw: &[u8]) -> MidiCables {
        let cfg = ConfigurationDescriptor::try_from_slice(raw).unwrap();
        find_midi_interface(&cfg).expect("should match").cables
    }

    #[test]
    fn one_cable_each_way() {
        let raw = ms_config(
            &[&in_jack(1, 0), &out_jack(2, 0)],
            &[(0x81, Some(&[2])), (0x01, Some(&[1]))],
        );
        assert_eq!(
            cables_of(&raw),
            MidiCables {
                from_device: 1,
                to_device: 1,
                name_index: [0; MAX_CABLES],
            }
        );
    }

    #[test]
    fn two_cables_named() {
        // The device receives on IN jacks 1, 2 (its OUT endpoint) and sends from OUT jacks 3, 4.
        let raw = ms_config(
            &[
                &in_jack(1, 4),
                &in_jack(2, 5),
                &out_jack(3, 6),
                &out_jack(4, 7),
            ],
            &[(0x81, Some(&[3, 4])), (0x01, Some(&[1, 2]))],
        );
        let cables = cables_of(&raw);
        assert_eq!((cables.from_device, cables.to_device), (2, 2));
        let mut want = [0; MAX_CABLES];
        want[..2].copy_from_slice(&[4, 5]);
        assert_eq!(cables.name_index, want);
    }

    #[test]
    fn sink_only() {
        let raw = ms_config(
            &[&in_jack(1, 0), &in_jack(2, 0), &in_jack(3, 0)],
            &[(0x02, Some(&[1, 2, 3]))],
        );
        let cables = cables_of(&raw);
        assert_eq!((cables.from_device, cables.to_device), (0, 3));
    }

    #[test]
    fn source_named_when_no_out_jack() {
        let raw = ms_config(
            &[&in_jack(1, 0), &out_jack(2, 8), &out_jack(3, 9)],
            &[(0x81, Some(&[2, 3])), (0x01, Some(&[1]))],
        );
        let cables = cables_of(&raw);
        assert_eq!((cables.from_device, cables.to_device), (2, 1));
        assert_eq!(cables.name_index[..3], [8, 9, 0]);
    }

    #[test]
    fn missing_cs_endpoint_counts_one() {
        let raw = ms_config(&[], &[(0x81, None), (0x01, None)]);
        let cables = cables_of(&raw);
        assert_eq!((cables.from_device, cables.to_device), (1, 1));
    }

    #[test]
    fn cs_endpoint_naming_no_jacks_counts_one() {
        let raw = ms_config(&[], &[(0x81, Some(&[])), (0x01, None)]);
        let cables = cables_of(&raw);
        assert_eq!((cables.from_device, cables.to_device), (1, 1));
    }

    #[test]
    fn cs_endpoint_after_an_interrupt_endpoint_is_skipped() {
        let mut body = heapless::Vec::<u8, 256>::new();
        body.extend_from_slice(&ms_iface(2)).unwrap();
        body.extend_from_slice(&[7, 0x05, 0x82, 0x03, 64, 0, 1])
            .unwrap(); // interrupt IN
        body.extend_from_slice(&cs_endpoint(&[1, 2, 3, 4, 5]))
            .unwrap();
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        body.extend_from_slice(&cs_endpoint(&[6, 7])).unwrap();
        let raw = cfg_bytes(&body);
        assert_eq!(cables_of(&raw).from_device, 2);
    }

    #[test]
    fn names_the_cables_of_a_device_declaring_many_jacks() {
        // 16 cables from the device, 8 to it, each cable's external jack declared too, the
        // embedded OUT jacks (the ones naming what the device sends) last.
        let mut body = heapless::Vec::<u8, 1024>::new();
        body.extend_from_slice(&ms_iface(2)).unwrap();
        body.extend_from_slice(&[7, 0x24, 0x01, 0x00, 0x01, 0, 0])
            .unwrap();
        for id in 1..=16 {
            body.extend_from_slice(&[6, 0x24, 0x02, 0x02, id, 0])
                .unwrap(); // external IN
        }
        for id in 17..=32 {
            body.extend_from_slice(&[7, 0x24, 0x03, 0x02, id, 0, 0])
                .unwrap(); // external OUT
        }
        for id in 33..=40 {
            body.extend_from_slice(&in_jack(id, 0)).unwrap();
        }
        for id in 41..=56 {
            body.extend_from_slice(&out_jack(id, 100 + id - 41))
                .unwrap();
        }
        let from: [u8; 16] = core::array::from_fn(|i| 41 + i as u8);
        let to: [u8; 8] = core::array::from_fn(|i| 33 + i as u8);
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        body.extend_from_slice(&cs_endpoint(&from)).unwrap();
        body.extend_from_slice(&bulk_ep(0x01)).unwrap();
        body.extend_from_slice(&cs_endpoint(&to)).unwrap();
        let total = (9 + body.len()) as u16;
        let mut raw = heapless::Vec::<u8, 1024>::new();
        raw.extend_from_slice(&[9, 0x02, 0, 0, 1, 1, 0, 0x80, 50])
            .unwrap();
        raw[2..4].copy_from_slice(&total.to_le_bytes());
        raw.extend_from_slice(&body).unwrap();

        let cables = cables_of(&raw);
        assert_eq!((cables.from_device, cables.to_device), (16, 8));
        let want: [u8; MAX_CABLES] = core::array::from_fn(|i| 100 + i as u8);
        assert_eq!(cables.name_index, want);
    }

    #[test]
    fn clamps_to_sixteen() {
        let jacks: [u8; 20] = core::array::from_fn(|i| i as u8 + 1);
        let raw = ms_config(&[], &[(0x01, Some(&jacks))]);
        let cables = cables_of(&raw);
        assert_eq!((cables.from_device, cables.to_device), (0, 16));
    }

    // --- decode_packets ---

    #[test]
    fn decodes_a_single_note_on() {
        // Cable 0, CIN 0x9 (Note On), channel 0, note 60, velocity 100.
        let buf = [0x09, 0x90, 60, 100];
        let out: heapless::Vec<[u8; 4], 16> = decode_packets(&buf).collect();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0], [0x09, 0x90, 60, 100]);
    }

    #[test]
    fn decodes_multiple_packets() {
        let buf = [0x09, 0x90, 60, 100, 0x08, 0x80, 60, 0];
        let out: heapless::Vec<[u8; 4], 16> = decode_packets(&buf).collect();
        assert_eq!(out.len(), 2);
        assert_eq!(out[1], [0x08, 0x80, 60, 0]);
    }

    #[test]
    fn skips_zero_padding() {
        // Devices zero-pad the rest of the 64-byte buffer. CIN 0 is reserved,
        // so a zero header byte is never a real packet.
        let mut buf = [0u8; 64];
        buf[..4].copy_from_slice(&[0x09, 0x90, 60, 100]);
        let out: heapless::Vec<[u8; 4], 16> = decode_packets(&buf).collect();
        assert_eq!(out.len(), 1, "padding must not become packets");
    }

    #[test]
    fn preserves_cable_number() {
        // Cable 2, CIN 0xB (Control Change).
        let buf = [0x2B, 0xB0, 7, 127];
        let out: heapless::Vec<[u8; 4], 16> = decode_packets(&buf).collect();
        assert_eq!(out[0][0] >> 4, 2, "cable number must survive");
    }

    #[test]
    fn passes_sysex_packets_through_untouched() {
        // CIN 0x4 = SysEx start/continue, CIN 0x5 = SysEx end with 1 byte.
        let buf = [0x04, 0xF0, 0x7E, 0x00, 0x05, 0xF7, 0, 0];
        let out: heapless::Vec<[u8; 4], 16> = decode_packets(&buf).collect();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], [0x04, 0xF0, 0x7E, 0x00]);
        assert_eq!(out[1], [0x05, 0xF7, 0, 0]);
    }

    #[test]
    fn ignores_a_trailing_partial_packet() {
        let buf = [0x09, 0x90, 60, 100, 0x08, 0x80];
        let out: heapless::Vec<[u8; 4], 16> = decode_packets(&buf).collect();
        assert_eq!(out.len(), 1, "a 2-byte tail is not a packet");
    }

    #[test]
    fn empty_buffer_yields_nothing() {
        let out: heapless::Vec<[u8; 4], 16> = decode_packets(&[]).collect();
        assert!(out.is_empty());
    }

    // --- MidiHost ---

    use crate::host::mock::{MockAlloc, MockState};
    use embassy_usb_driver::host::HostError;

    fn bidir_cfg() -> heapless::Vec<u8, 256> {
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&ms_iface(2)).unwrap();
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        body.extend_from_slice(&bulk_ep(0x01)).unwrap();
        cfg_bytes(&body)
    }

    #[test]
    fn registers_bidirectional_device_and_claims_both_pipes() {
        let state = MockState::leak();
        let alloc = MockAlloc::new(state);
        let raw = bidir_cfg();
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        let host = MidiHost::try_register(&alloc, 1, None, &cfg).expect("register");
        assert!(host.can_send());
        assert_eq!(state.allocs.borrow().len(), 2, "one IN pipe + one OUT pipe");
    }

    #[test]
    fn sink_only_device_registers_without_an_in_pipe() {
        let state = MockState::leak();
        let alloc = MockAlloc::new(state);
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&ms_iface(1)).unwrap();
        body.extend_from_slice(&bulk_ep(0x02)).unwrap();
        let raw = cfg_bytes(&body);
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        let host = MidiHost::try_register(&alloc, 1, None, &cfg).expect("synth must register");
        assert!(host.can_send());
        assert!(!host.can_receive());
        assert_eq!(state.allocs.borrow().len(), 1, "OUT pipe only");
    }

    #[test]
    fn rejects_when_rx_pipe_is_unavailable() {
        let state = MockState::leak();
        *state.alloc_err.borrow_mut() = Some(HostError::OutOfPipes);
        let alloc = MockAlloc::new(state);
        let raw = bidir_cfg();
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        let err = MidiHost::try_register(&alloc, 1, None, &cfg);
        assert!(matches!(err, Err(MidiError::NoPipe(_))));
    }

    #[test]
    fn rejects_non_midi_device_at_register() {
        let state = MockState::leak();
        let alloc = MockAlloc::new(state);
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&[9, 0x04, 0, 0, 1, 0x03, 0x01, 1, 0])
            .unwrap();
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        let raw = cfg_bytes(&body);
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();

        assert!(matches!(
            MidiHost::try_register(&alloc, 1, None, &cfg),
            Err(MidiError::NoMidiInterface)
        ));
    }

    #[test]
    fn read_yields_scripted_packets() {
        let state = MockState::leak();
        let mut data = heapless::Vec::<u8, 1024>::new();
        data.extend_from_slice(&[0x09, 0x90, 60, 100, 0x08, 0x80, 60, 0])
            .unwrap();
        state.script.borrow_mut().reads.push(data).unwrap();

        let alloc = MockAlloc::new(state);
        let raw = bidir_cfg();
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();
        let mut host = MidiHost::try_register(&alloc, 1, None, &cfg).unwrap();

        let mut out = [[0u8; 4]; 16];
        let n = embassy_futures::block_on(host.read(&mut out)).expect("read");
        assert_eq!(n, 2);
        assert_eq!(out[0], [0x09, 0x90, 60, 100]);
        assert_eq!(out[1], [0x08, 0x80, 60, 0]);
    }

    #[test]
    fn write_sends_packet_bytes() {
        let state = MockState::leak();
        let alloc = MockAlloc::new(state);
        let raw = bidir_cfg();
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();
        let mut host = MidiHost::try_register(&alloc, 1, None, &cfg).unwrap();

        embassy_futures::block_on(host.write(&[[0x09, 0x90, 64, 127]])).expect("write");
        assert_eq!(&state.log.borrow().sent[..], &[0x09, 0x90, 64, 127]);
    }

    #[test]
    fn write_to_source_only_device_is_not_supported() {
        let state = MockState::leak();
        let alloc = MockAlloc::new(state);
        let mut body = heapless::Vec::<u8, 128>::new();
        body.extend_from_slice(&ms_iface(1)).unwrap();
        body.extend_from_slice(&bulk_ep(0x81)).unwrap();
        let raw = cfg_bytes(&body);
        let cfg = ConfigurationDescriptor::try_from_slice(&raw).unwrap();
        let mut host = MidiHost::try_register(&alloc, 1, None, &cfg).unwrap();

        assert!(!host.can_send());
        assert!(matches!(
            embassy_futures::block_on(host.write(&[[0x09, 0x90, 64, 127]])),
            Err(MidiError::NotSupported)
        ));
    }
}
