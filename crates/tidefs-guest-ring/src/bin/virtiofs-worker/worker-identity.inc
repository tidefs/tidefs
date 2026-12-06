{ let ok = pid > 0 && socket_peercred(&peer)?.pid.as_raw_pid() == pid; if !ok { return Err(invalid("worker peer PID mismatch")); } }
