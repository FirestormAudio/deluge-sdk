//! Faults: a panic or a failed check, as the page's fault panel shows it, with the backtrace that follows it
//! symbolized.

use deluge_events::site_record::KIND_CONTRACT;
use deluge_events_decode::render_text;
use deluge_events_decode::stream::Event;
use deluge_events_tool::output::{Context, hex};

use super::protocol::{Fault, Frame};

/// The fault @p e is, at device time @p t_ns: a panic, or a failed check (a contract site's frame); `None` for any
/// other event.
pub(crate) fn fault_of(ctx: &Context, build_id: &[u8], t_ns: u64, e: &Event) -> Option<Fault> {
    let fault = |site, text: String, location: Option<(&str, u32)>| Fault {
        t_ns,
        site,
        ecode: ecode_of(&text),
        text,
        file: location.map(|(f, _)| f.to_owned()),
        line: location.map(|(_, l)| l),
        build_id: hex(build_id),
        backtrace: Vec::new(),
    };
    match e {
        Event::Panic { message, .. } => Some(fault(None, message.clone(), None)),
        Event::Log { id, args, .. } => {
            let s = ctx.sites.get(id).filter(|s| s.kind == KIND_CONTRACT)?;
            Some(fault(
                Some(*id),
                render_text(&s.site(), args),
                ctx.location_of(s),
            ))
        }
        _ => None,
    }
}

/// A check's E-code: its message's first word when that is `E` and digits.
fn ecode_of(text: &str) -> Option<String> {
    let word = text.split(' ').next()?;
    let digits = word.strip_prefix('E')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| word.to_owned())
}

/// Attaches @p e's PCs to @p f, when @p e is a backtrace: a frame per function at each PC, innermost first, with its
/// file and line where the image's DWARF gives them (one with only its address where the ELF does not say).
pub(crate) fn attach_backtrace(f: &mut Fault, ctx: &Context, e: &Event) -> bool {
    let Event::Backtrace { scanned, pcs, .. } = e else {
        return false;
    };
    let frames = ctx.backtrace_frames(pcs, *scanned);
    for (pc, found) in pcs.iter().zip(frames) {
        let addr = format!("{pc:#010x}");
        if found.is_empty() {
            f.backtrace.push(Frame {
                addr,
                function: None,
                file: None,
                line: None,
            });
            continue;
        }
        for fr in found {
            let (file, line) = fr.location.unzip();
            f.backtrace.push(Frame {
                addr: addr.clone(),
                function: Some(fr.function),
                file,
                line,
            });
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use deluge_events_decode::stream::DeviceSite;

    fn ctx() -> Context {
        let mut c = Context::default();
        c.sites.insert(
            40,
            DeviceSite {
                at: 0,
                kind: KIND_CONTRACT,
                level: 4,
                arg_types: vec![deluge_events::ArgType::U32 as u8],
                channel: "contract".into(),
                format: "E380 voice {} gone".into(),
                location: Some(("src/voice.cpp".into(), 77)),
            },
        );
        c
    }

    #[test]
    fn a_failed_check_is_a_fault_with_its_code_and_location() {
        let e = Event::Log {
            ticks: 1,
            id: 40,
            args: 7u32.to_le_bytes().to_vec(),
        };
        let f = fault_of(&ctx(), &[0xab, 0xcd], 500, &e).unwrap();
        assert_eq!(f.text, "E380 voice 7 gone");
        assert_eq!(f.ecode.as_deref(), Some("E380"));
        assert_eq!(
            (f.file.as_deref(), f.line, f.site),
            (Some("src/voice.cpp"), Some(77), Some(40))
        );
        assert_eq!((f.t_ns, f.build_id.as_str()), (500, "abcd"));
    }

    #[test]
    fn a_panic_is_a_fault_and_other_events_are_not() {
        let f = fault_of(
            &ctx(),
            &[],
            9,
            &Event::Panic {
                ticks: 0,
                message: "boom".into(),
            },
        )
        .unwrap();
        assert_eq!((f.text.as_str(), f.site, f.ecode), ("boom", None, None));
        assert!(
            fault_of(
                &ctx(),
                &[],
                9,
                &Event::Text {
                    ticks: 0,
                    line: "E1 x".into()
                }
            )
            .is_none()
        );
    }

    #[test]
    fn a_backtrace_without_an_elf_keeps_each_pc_as_an_address() {
        let mut f = fault_of(
            &ctx(),
            &[],
            0,
            &Event::Panic {
                ticks: 0,
                message: "boom".into(),
            },
        )
        .unwrap();
        let bt = Event::Backtrace {
            ticks: 0,
            scanned: false,
            truncated: false,
            pcs: vec![0x1000, 0x2004],
        };
        assert!(attach_backtrace(&mut f, &ctx(), &bt));
        let addrs: Vec<_> = f.backtrace.iter().map(|fr| fr.addr.as_str()).collect();
        assert_eq!(addrs, ["0x00001000", "0x00002004"]);
        assert!(!attach_backtrace(
            &mut f,
            &ctx(),
            &Event::Panic {
                ticks: 0,
                message: "x".into()
            }
        ));
    }
}
