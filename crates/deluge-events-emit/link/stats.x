/* Stat records: loaded and written, so the heartbeat finds every stat to report. */
SECTIONS {
    .deluge.stats : ALIGN(8) {
        __deluge_stats_start = .;
        KEEP(*(.deluge.stats))
        __deluge_stats_end = .;
    } > RAM
} INSERT AFTER .rodata;
