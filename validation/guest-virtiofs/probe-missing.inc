static int is_missing(int fd, int error) { return fd == -1 && error == ENOENT; }
