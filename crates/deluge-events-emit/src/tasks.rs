//! Embassy's task tracks, at the trace floor (`executor-trace`): the executor calls these hooks as it spawns, wakes,
//! polls and frees tasks, and each writes a `TASK` frame naming the executor and the task by their addresses, which
//! the decoder names by their symbols. A task's wait from its wake to its poll is the decoder's to derive.
//!
//! The frames come at hundreds of kilobytes a second, more than the probe drains, so they are written only while the
//! `tasks` channel is at trace (`--level tasks=trace`); otherwise each hook is a load and a branch.
//!
//! A wake may come from an interrupt; a frame written while the ring is held elsewhere is lost, not nested.

use deluge_events::site::{TaskEvent, task_body};

/// The `tasks` channel is at trace: the hooks write.
fn wanted() -> bool {
    crate::dlog_channels::tasks.admits(dlog::Level::Trace)
}

fn emit(what: TaskEvent, executor: u32, task: u32) {
    if wanted() {
        crate::emit(&task_body(what, executor, task));
    }
}

#[unsafe(no_mangle)]
fn _embassy_trace_poll_start(_executor_id: u32) {}

#[unsafe(no_mangle)]
fn _embassy_trace_task_new(executor_id: u32, task_id: u32) {
    emit(TaskEvent::New, executor_id, task_id);
}

#[unsafe(no_mangle)]
fn _embassy_trace_task_end(executor_id: u32, task_id: u32) {
    emit(TaskEvent::Gone, executor_id, task_id);
}

#[unsafe(no_mangle)]
fn _embassy_trace_task_exec_begin(executor_id: u32, task_id: u32) {
    emit(TaskEvent::Begin, executor_id, task_id);
}

#[unsafe(no_mangle)]
fn _embassy_trace_task_exec_end(executor_id: u32, task_id: u32) {
    emit(TaskEvent::End, executor_id, task_id);
}

#[unsafe(no_mangle)]
fn _embassy_trace_task_ready_begin(executor_id: u32, task_id: u32) {
    emit(TaskEvent::Ready, executor_id, task_id);
}

#[unsafe(no_mangle)]
fn _embassy_trace_executor_idle(executor_id: u32) {
    emit(TaskEvent::Idle, executor_id, 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use deluge_events_decode::stream::{Decoder, Event};

    #[test]
    fn the_hooks_write_only_while_the_tasks_channel_is_at_trace() {
        let level = &crate::dlog_channels::tasks.level;
        assert!(!wanted(), "a channel starts at debug");
        level.store(
            dlog::Level::Trace as u8,
            core::sync::atomic::Ordering::Relaxed,
        );
        assert!(wanted());
        level.store(
            dlog::Level::Debug as u8,
            core::sync::atomic::Ordering::Relaxed,
        );
    }

    #[test]
    fn a_frame_decodes_as_the_task_event_it_names() {
        let b = task_body(TaskEvent::Ready, 0x2005_de08, 0x2005_19e0);
        let mut frame = vec![(b.len() + 1) as u8, b[0], 1];
        frame.extend_from_slice(&b[1..]);
        let events = Decoder::new().feed(&frame);
        assert_eq!(
            events,
            [Event::Task {
                ticks: 1,
                executor: 0x2005_de08,
                task: 0x2005_19e0,
                what: TaskEvent::Ready
            }]
        );
    }
}
