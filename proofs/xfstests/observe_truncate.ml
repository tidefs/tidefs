(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Sparse_truncate

let require ok message = if not ok then failwith message
let identity (s : Unix.stats) = (s.st_dev, s.st_ino)

let verify image id fd count =
  let stat = Unix.fstat fd in
  require (identity stat = id) "open file identity changed";
  require (stat.Unix.st_size = eof image) (Printf.sprintf "wrong EOF at step %d" count);
  require (Unix.lseek fd 0 Unix.SEEK_SET = 0) "wrong seek result";
  let buffer = Bytes.create 16384 in
  let rec compare at =
    let n = Unix.read fd buffer 0 (Bytes.length buffer) in
    if n = 0 then require (at = eof image) "short read before expected EOF"
    else begin
      for i = 0 to n - 1 do
        if not (match_byte image (at + i) (Char.code (Bytes.get buffer i))) then
          failwith (Printf.sprintf "wrong byte at offset %d in step %d" (at + i) count)
      done;
      compare (at + n)
    end
  in
  compare 0

let run root =
  let file = Filename.concat root "tidefs-truncate.image" in
  let fd = Unix.openfile file [Unix.O_RDWR; Unix.O_CREAT; Unix.O_EXCL] 0o600 in
  let image = ref empty and count = ref 0 in
  let id = identity (Unix.fstat fd) in
  let check op =
    image := step !image op;
    incr count;
    verify !image id fd !count
  in
  let store offset seed =
    let bytes = Bytes.init 512 (fun i -> Char.chr (1 + (seed + i) mod 251)) in
    require (Unix.lseek fd offset Unix.SEEK_SET = offset) "wrong seek to write offset";
    require (Unix.single_write fd bytes 0 512 = 512) "short write";
    check (Store (offset, List.init 512 (fun i -> Char.code (Bytes.get bytes i))))
  in
  let resize size =
    let position = Unix.lseek fd 0 Unix.SEEK_CUR in
    Unix.ftruncate fd size;
    require (Unix.lseek fd 0 Unix.SEEK_CUR = position) "ftruncate changed file offset";
    check (SetLength (true, size))
  in
  Fun.protect ~finally:(fun () -> Unix.close fd) (fun () ->
    verify empty id fd 0;
    store 0 17; store 65519 42; resize 65793; resize 98331;
    store 4093 11; resize 4117; resize 131101;
    for i = 1 to 48 do
      store ((i * 7919) mod 131071) i;
      resize ((i * 15731) mod 131071)
    done;
    let ro = Unix.openfile file [Unix.O_RDONLY] 0 in
    Fun.protect ~finally:(fun () -> Unix.close ro) (fun () ->
      require (identity (Unix.fstat ro) = id) "read-only handle is not the held file";
      (match Unix.ftruncate ro 0 with
      | () -> failwith "ftruncate through read-only descriptor succeeded"
      | exception Unix.Unix_error ((Unix.EBADF | Unix.EINVAL), _, _) -> ());
      check (SetLength (false, 0)));
    require (identity (Unix.lstat file) = id) "fixture name changed during observation");
  Unix.unlink file;
  Printf.printf "generic/014 companion: %d steps matched byte, EOF, cursor and held-file checks\n" !count

let () =
  match Array.to_list Sys.argv with
  | [_; root] -> run root
  | _ -> prerr_endline "usage: observe-truncate PRIVATE_EMPTY_DIRECTORY"; exit 2
