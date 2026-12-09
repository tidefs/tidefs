{ let sync = flags & 1052672; let flags = if arm && write && matches!(sync, 4096 | 1052672) { flags & !1052672 } else { flags }; if arm && (flags & 165888) == flags { 0 } else { flags } }
