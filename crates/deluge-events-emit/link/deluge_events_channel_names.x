/* Channel name records (dlog's and C/C++ channels'): never loaded. A host lists an image's channels by them and
   hashes each name to find its records in .deluge.channels. */
SECTIONS {
    .deluge.channel_names 0 (INFO) : { KEEP(*(.deluge.channel_names)) }
} INSERT AFTER .comment;
