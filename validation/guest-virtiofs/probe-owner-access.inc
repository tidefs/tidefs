expect(root, R_OK | X_OK, 0) || expect(file, F_OK, 0) || expect(file, R_OK, 0) || expect(file, X_OK, EACCES) || expect(file, W_OK, EROFS) || expect(absent, F_OK, ENOENT)
