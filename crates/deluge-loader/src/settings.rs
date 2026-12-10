//! The loader's settings record in its flash sector: the one write path the loader's `SETTINGS`
//! screen and the probe's settings writer (`hw-tests/settings-writer`) share.
//!
//! The record's format is [`deluge_image::settings`]'s. A write erases the sector, programs the
//! encoded record at its start and reads the record back; an erase reads the whole sector back
//! blank. The hardware is a [`SettingsSector`], so the order and the checks are pinned by tests
//! here: `device::settings` is the Deluge's.
//!
//! The writer's requests ([`Op`]) are parsed and turned into the change they make ([`plan`]) here
//! too, so a request the loader's own code would not write is refused before the flash sees it.

use deluge_image::settings::{RECORD_LEN, Settings, decode, encode};

/// The settings sector's raw erase, program and read, with no checks of their own.
pub trait SettingsSector {
    /// Erase the whole sector.
    fn erase(&mut self);
    /// Program `record` at the start of the sector, which is erased.
    fn program(&mut self, record: &[u8; RECORD_LEN]);
    /// The whole sector as the flash holds it, never through a cache.
    fn read(&self) -> &[u8];
}

/// Why a write or an erase did not stick. The sector may be partly written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    /// The record did not read back as programmed.
    Verify,
    /// The sector did not read back blank after the erase.
    NotBlank,
}

/// The record at the start of `sector`.
fn record_of(sector: &[u8]) -> [u8; RECORD_LEN] {
    let mut r = [0xFF; RECORD_LEN];
    let n = sector.len().min(RECORD_LEN);
    r[..n].copy_from_slice(&sector[..n]);
    r
}

/// The stored settings, or [`Settings::default`] for a blank or invalid record.
pub fn read<S: SettingsSector>(s: &S) -> Settings {
    decode(&record_of(s.read())).unwrap_or_default()
}

/// Erase the sector and program `record` at its start; it must read back byte for byte.
pub fn write_record<S: SettingsSector>(
    s: &mut S,
    record: &[u8; RECORD_LEN],
) -> Result<(), WriteError> {
    s.erase();
    s.program(record);
    if record_of(s.read()) == *record {
        Ok(())
    } else {
        Err(WriteError::Verify)
    }
}

/// Store `settings`: [`write_record`] of their encoding.
pub fn write<S: SettingsSector>(s: &mut S, settings: &Settings) -> Result<(), WriteError> {
    write_record(s, &encode(settings))
}

/// Erase the sector; it must read back all `0xFF`.
pub fn erase<S: SettingsSector>(s: &mut S) -> Result<(), WriteError> {
    s.erase();
    if s.read().iter().all(|&b| b == 0xFF) {
        Ok(())
    } else {
        Err(WriteError::NotBlank)
    }
}

/// What a settings sector holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    /// Every byte `0xFF`: the loader reads the defaults.
    Blank,
    /// A record that decodes to these settings.
    Record(Settings),
    /// Neither: the loader reads the defaults.
    Invalid,
}

/// What `sector` holds.
pub fn stored(sector: &[u8]) -> Stored {
    if sector.iter().all(|&b| b == 0xFF) {
        Stored::Blank
    } else {
        decode(&record_of(sector)).map_or(Stored::Invalid, Stored::Record)
    }
}

/// The request word for [`Op::SetDevMode`].
pub const OP_SET_DEV_MODE: u32 = 1;
/// The request word for [`Op::WriteRecord`].
pub const OP_WRITE_RECORD: u32 = 2;
/// The request word for [`Op::Erase`].
pub const OP_ERASE: u32 = 3;

/// What a settings writer is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Turn dev mode on or off, keeping the auto-boot setting.
    SetDevMode(bool),
    /// Store this record, which decodes: the restore of a backed-up record.
    WriteRecord([u8; RECORD_LEN]),
    /// Erase the sector: the restore of a blank backup.
    Erase,
}

/// Why a request was refused before anything was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not an operation this writer knows.
    UnknownOp,
    /// [`OP_SET_DEV_MODE`]'s argument is neither `0` nor `1`.
    BadArgument,
    /// [`OP_WRITE_RECORD`]'s record does not decode.
    BadRecord,
}

impl Op {
    /// The request `op`, with its argument word `arg` and record bytes `record` (each read only by
    /// the operation that takes it).
    pub fn parse(op: u32, arg: u32, record: [u8; RECORD_LEN]) -> Result<Op, Refusal> {
        match op {
            OP_SET_DEV_MODE => match arg {
                0 => Ok(Op::SetDevMode(false)),
                1 => Ok(Op::SetDevMode(true)),
                _ => Err(Refusal::BadArgument),
            },
            OP_WRITE_RECORD => match decode(&record) {
                Some(_) => Ok(Op::WriteRecord(record)),
                None => Err(Refusal::BadRecord),
            },
            OP_ERASE => Ok(Op::Erase),
            _ => Err(Refusal::UnknownOp),
        }
    }
}

/// The change an [`Op`] makes to the sector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Erase the sector and store this record.
    Write([u8; RECORD_LEN]),
    /// Erase the sector.
    Erase,
}

/// What `op` writes over the sector that now holds `current`. Dev mode is set on the stored
/// settings, or on [`Settings::default`] when the record is blank or invalid, as the loader reads
/// them.
pub fn plan(op: Op, current: &[u8]) -> Change {
    match op {
        Op::SetDevMode(on) => {
            let mut s = decode(&record_of(current)).unwrap_or_default();
            s.dev_mode = on;
            Change::Write(encode(&s))
        }
        Op::WriteRecord(record) => Change::Write(record),
        Op::Erase => Change::Erase,
    }
}

/// Make `change` and read it back.
pub fn apply<S: SettingsSector>(s: &mut S, change: Change) -> Result<(), WriteError> {
    match change {
        Change::Write(record) => write_record(s, &record),
        Change::Erase => erase(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deluge_image::settings::AutoBoot;

    const SECTOR: usize = 0x1_0000;

    /// A sector that behaves as NOR flash: an erase sets every bit, a program only clears bits.
    /// `stuck` makes both do nothing, as a write-protected part does.
    struct Fake {
        bytes: Vec<u8>,
        stuck: bool,
        log: Vec<&'static str>,
    }

    impl Fake {
        fn holding(head: &[u8]) -> Self {
            let mut bytes = vec![0xFF; SECTOR];
            bytes[..head.len()].copy_from_slice(head);
            Self {
                bytes,
                stuck: false,
                log: Vec::new(),
            }
        }
    }

    impl SettingsSector for Fake {
        fn erase(&mut self) {
            self.log.push("erase");
            if !self.stuck {
                self.bytes.fill(0xFF);
            }
        }
        fn program(&mut self, record: &[u8; RECORD_LEN]) {
            self.log.push("program");
            if !self.stuck {
                for (b, r) in self.bytes.iter_mut().zip(record) {
                    *b &= r;
                }
            }
        }
        fn read(&self) -> &[u8] {
            &self.bytes
        }
    }

    fn settings(dev_mode: bool, auto_boot: AutoBoot) -> Settings {
        Settings {
            dev_mode,
            auto_boot,
        }
    }

    /// The rig's record: v2, dev mode off, instant boot.
    const RIG: [u8; RECORD_LEN] = [
        0x44, 0x53, 0x45, 0x54, 0x02, 0x00, 0x00, 0x00, 0x0b, 0xda, 0xc7, 0xe2,
    ];

    #[test]
    fn the_rig_s_record_decodes_as_dev_mode_off_and_instant() {
        assert_eq!(decode(&RIG), Some(settings(false, AutoBoot::Instant)));
    }

    #[test]
    fn a_write_erases_then_programs_the_encoded_record_and_reads_it_back() {
        let mut f = Fake::holding(&[0x00; 64]);
        let s = settings(true, AutoBoot::Secs(7));
        assert_eq!(write(&mut f, &s), Ok(()));
        assert_eq!(f.log, ["erase", "program"]);
        assert_eq!(f.bytes[..RECORD_LEN], encode(&s));
        assert!(f.bytes[RECORD_LEN..].iter().all(|&b| b == 0xFF));
        assert_eq!(read(&f), s);
    }

    #[test]
    fn a_write_that_does_not_stick_fails_even_for_the_default_settings() {
        // A blank sector reads as the defaults: only the record's bytes say the write took.
        let mut f = Fake::holding(&[]);
        f.stuck = true;
        assert_eq!(write(&mut f, &Settings::default()), Err(WriteError::Verify));
    }

    #[test]
    fn a_blank_or_invalid_record_reads_as_the_defaults() {
        assert_eq!(read(&Fake::holding(&[])), Settings::default());
        assert_eq!(read(&Fake::holding(&[0x00; 12])), Settings::default());
        assert_eq!(
            read(&Fake::holding(&RIG)),
            settings(false, AutoBoot::Instant)
        );
    }

    #[test]
    fn an_erase_must_read_back_blank_across_the_sector() {
        let mut f = Fake::holding(&RIG);
        assert_eq!(erase(&mut f), Ok(()));
        assert_eq!(f.log, ["erase"]);
        let mut stuck = Fake::holding(&RIG);
        stuck.stuck = true;
        assert_eq!(erase(&mut stuck), Err(WriteError::NotBlank));
        let mut tail = Fake::holding(&[]);
        tail.bytes[SECTOR - 1] = 0;
        tail.stuck = true;
        assert_eq!(erase(&mut tail), Err(WriteError::NotBlank));
    }

    #[test]
    fn requests_parse_to_their_ops() {
        let none = [0u8; RECORD_LEN];
        assert_eq!(
            Op::parse(OP_SET_DEV_MODE, 1, none),
            Ok(Op::SetDevMode(true))
        );
        assert_eq!(
            Op::parse(OP_SET_DEV_MODE, 0, none),
            Ok(Op::SetDevMode(false))
        );
        assert_eq!(
            Op::parse(OP_SET_DEV_MODE, 2, none),
            Err(Refusal::BadArgument)
        );
        assert_eq!(Op::parse(OP_WRITE_RECORD, 0, RIG), Ok(Op::WriteRecord(RIG)));
        assert_eq!(Op::parse(OP_ERASE, 0, none), Ok(Op::Erase));
        for op in [0, 4, u32::MAX] {
            assert_eq!(Op::parse(op, 0, RIG), Err(Refusal::UnknownOp), "{op}");
        }
    }

    #[test]
    fn a_record_to_write_must_decode() {
        let mut torn = RIG;
        torn[9] ^= 1;
        for bad in [torn, [0xFF; RECORD_LEN], [0x00; RECORD_LEN]] {
            assert_eq!(Op::parse(OP_WRITE_RECORD, 0, bad), Err(Refusal::BadRecord));
        }
    }

    #[test]
    fn dev_mode_keeps_the_stored_auto_boot() {
        let change = plan(Op::SetDevMode(true), &RIG);
        assert_eq!(
            change,
            Change::Write(encode(&settings(true, AutoBoot::Instant)))
        );
        let on = encode(&settings(true, AutoBoot::Never));
        assert_eq!(
            plan(Op::SetDevMode(false), &on),
            Change::Write(encode(&settings(false, AutoBoot::Never)))
        );
    }

    #[test]
    fn dev_mode_over_a_blank_or_invalid_record_starts_from_the_defaults() {
        let want = Change::Write(encode(&settings(true, Settings::default().auto_boot)));
        assert_eq!(plan(Op::SetDevMode(true), &[0xFF; SECTOR]), want);
        let mut torn = RIG;
        torn[0] = b'X';
        assert_eq!(plan(Op::SetDevMode(true), &torn), want);
    }

    #[test]
    fn a_record_and_an_erase_are_written_as_given() {
        assert_eq!(plan(Op::WriteRecord(RIG), &[0x00; 12]), Change::Write(RIG));
        assert_eq!(plan(Op::Erase, &RIG), Change::Erase);
    }

    #[test]
    fn a_sector_is_blank_a_record_or_invalid() {
        assert_eq!(stored(&[0xFF; SECTOR]), Stored::Blank);
        assert_eq!(
            stored(&Fake::holding(&RIG).bytes),
            Stored::Record(settings(false, AutoBoot::Instant))
        );
        assert_eq!(stored(&Fake::holding(&[0x00; 12]).bytes), Stored::Invalid);
        // A record's first byte blank, a byte past it not: not a blank sector.
        let mut tail = vec![0xFF; SECTOR];
        tail[100] = 0;
        assert_eq!(stored(&tail), Stored::Invalid);
    }

    #[test]
    fn apply_writes_and_reads_back() {
        let mut f = Fake::holding(&[]);
        assert_eq!(apply(&mut f, Change::Write(RIG)), Ok(()));
        assert_eq!(f.bytes[..RECORD_LEN], RIG);
        assert_eq!(apply(&mut f, Change::Erase), Ok(()));
        assert!(f.bytes.iter().all(|&b| b == 0xFF));
        assert_eq!(f.log, ["erase", "program", "erase"]);
    }
}
