/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    char bytes[64];
    int file, directory, file_sync, file_error, mount_sync, mount_error, read_error;
    ssize_t count;

    if (argc != 4)
        return 2;
    file = open(argv[2], O_RDONLY | O_CLOEXEC);
    directory = open(argv[3], O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (file < 0 || directory < 0) {
        perror("open native sync fixture");
        return 3;
    }
    errno = 0;
    count = pread(file, bytes, sizeof(bytes), 0);
    read_error = errno;
    errno = 0;
    file_sync = fsync(file);
    file_error = errno;
    errno = 0;
    mount_sync = syncfs(directory);
    mount_error = errno;
    if (!strcmp(argv[1], "clean")) {
        if (count <= 0 || file_sync || mount_sync) {
            fprintf(stderr, "clean read=%zd/%d fsync=%d/%d syncfs=%d/%d\n",
                    count, read_error, file_sync, file_error, mount_sync, mount_error);
            return 4;
        }
        puts("M3:clean-file-fsync-and-syncfs-confirmed");
    } else if (!strcmp(argv[1], "fenced")) {
        if (count != -1 || read_error != EIO) {
            fprintf(stderr, "fenced read=%zd/%d\n", count, read_error);
            return 5;
        }
        puts("M3:read-corruption-fenced-native-writer");
        if (file_sync != -1 || file_error != EIO) {
            fprintf(stderr, "fenced fsync=%d/%d\n", file_sync, file_error);
            return 6;
        }
        puts("M3:file-fsync-reported-native-fence");
        if (mount_sync != -1 || mount_error != EIO) {
            fprintf(stderr, "fenced syncfs=%d/%d\n", mount_sync, mount_error);
            return 7;
        }
        puts("M3:syncfs-reported-native-fence");
    } else {
        return 8;
    }
    return close(directory) || close(file);
}
