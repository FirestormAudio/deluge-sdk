//! `Thru`: input passed from one connection to another ends a SysEx its source broke off.

use deluge_midi::connection::Thru;
use deluge_midi::{Sysex7Status, Ump, sysex7};

fn note_on(group: u8) -> Ump {
    Ump {
        words: [0x2090_3C40 | u32::from(group) << 24, 0, 0, 0],
    }
}

fn clock(group: u8) -> Ump {
    Ump {
        words: [0x10F8_0000 | u32::from(group) << 24, 0, 0, 0],
    }
}

#[test]
fn a_message_inside_its_groups_sysex_breaks_it_off() {
    let mut thru = Thru::new();
    assert_eq!(
        thru.broken(&sysex7(0, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6])),
        None
    );
    assert_eq!(
        thru.broken(&clock(0)),
        None,
        "real-time passes inside a SysEx"
    );
    assert_eq!(thru.broken(&note_on(0)), Some(0));
    assert_eq!(
        thru.broken(&note_on(0)),
        None,
        "once ended, nothing more to end"
    );
}

#[test]
fn another_groups_message_does_not_break_a_sysex_off() {
    let mut thru = Thru::new();
    thru.broken(&sysex7(2, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]));
    assert_eq!(thru.broken(&note_on(0)), None);
    assert_eq!(
        thru.broken(&sysex7(2, Sysex7Status::End, &[7])),
        None,
        "it ends whole"
    );
    assert_eq!(thru.broken(&note_on(2)), None);
}

#[test]
fn a_new_sysex_on_an_open_group_breaks_the_old_one_off() {
    let mut thru = Thru::new();
    thru.broken(&sysex7(1, Sysex7Status::Start, &[1, 2, 3, 4, 5, 6]));
    assert_eq!(thru.broken(&sysex7(1, Sysex7Status::Start, &[9])), Some(1));
    assert_eq!(
        thru.broken(&sysex7(1, Sysex7Status::Continue, &[9])),
        None,
        "the new one is open"
    );
    assert_eq!(
        thru.broken(&sysex7(1, Sysex7Status::Complete, &[9])),
        Some(1)
    );
    assert_eq!(
        thru.broken(&note_on(1)),
        None,
        "a Complete leaves nothing open"
    );
}
