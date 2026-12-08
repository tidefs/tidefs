(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Xattr_dirsync

let check input =
  let rec check_at i =
    let actual = try Some (input_byte input) with End_of_file -> None in
    if actual <> expected_073 i then failwith (Printf.sprintf "wrong replay byte or EOF at %d" i);
    if i < expected_eof_073 then check_at (i + 1)
  in
  check_at 0

let verify path =
  let input = open_in_bin path in
  Fun.protect ~finally:(fun () -> close_in input) (fun () -> check input)

let test () =
  let path = Filename.temp_file "dirsync-recovery" ".bin" in
  Fun.protect ~finally:(fun () -> Sys.remove path) (fun () ->
    let write data =
      let out = open_out_bin path in
      Fun.protect ~finally:(fun () -> close_out out) (fun () -> output_string out data)
    in
    let rejects data = write data; try verify path; false with Failure _ -> true in
    let prefix = String.make 8192 '\xaa' and suffix = String.make 8192 '\xbb' in
    assert (expected_eof_073 = 16384);
    write (prefix ^ suffix); verify path;
    assert (rejects prefix);
    assert (rejects (prefix ^ prefix));
    assert (rejects (prefix ^ suffix ^ "\000")))

let () = match Array.to_list Sys.argv with
  | [_] -> test (); print_endline "generic/073: accepts exact file replay, rejects stale, short, and oversized images"
  | [_; path] -> verify path
  | _ -> failwith "expected one recovered file path"
