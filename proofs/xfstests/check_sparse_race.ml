(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Sparse_race

let check_size supported bytes =
  bytes >= 0 && bytes mod 1024 = 0 && accepts_size supported (bytes / 1024)

let verify path size expected =
  let input = open_in_bin path in
  Fun.protect ~finally:(fun () -> close_in input) (fun () ->
    if in_channel_length input <> size then failwith ("wrong EOF: " ^ path);
    for i = 0 to size - 1 do
      if Some (input_byte input) <> expected i then
        failwith (Printf.sprintf "%s: wrong byte at %d" path i)
    done;
    if (try ignore (input_byte input); true with End_of_file -> false) then
      failwith ("extra byte: " ^ path))

let verify_race supported size path =
  if not (check_size supported size) then failwith "invalid race EOF";
  verify path size (fun _ -> Some 0)

let verify_fstest mapped sparse pairs block_size round child index path =
  if pairs <= 0 || block_size <= 0 then failwith "invalid fstest geometry";
  verify path (block_size * fstest_eof mapped sparse pairs)
    (fun offset -> fstest_block mapped sparse pairs round child index (offset / block_size))

let test () =
  assert (List.for_all (check_size true) [0; 4096; 20480; 36864; 53248; 69632; 86016; 102400]);
  assert (check_size false 102400 && not (check_size false 86016));
  assert (not (check_size true 16384) && not (check_size true 4097));
  let path = Filename.temp_file "sparse-race" ".bin" in
  Fun.protect ~finally:(fun () -> Sys.remove path) (fun () ->
    let write data =
      let out = open_out_bin path in
      Fun.protect ~finally:(fun () -> close_out out) (fun () -> output_string out data)
    in
    let rejects f = try f (); false with Failure _ -> true in
    write (String.make 4096 '\000'); verify_race true 4096 path;
    assert (rejects (fun () -> verify_race false 4096 path));
    write (String.make 4095 '\000' ^ "X");
    assert (rejects (fun () -> verify_race true 4096 path));
    let sparse mapped = verify_fstest mapped true 2 2 1 2 3 path in
    write "\006\006\000\000\008\008\000\000"; sparse true;
    assert (rejects (fun () -> sparse false));
    write "\006\006\000\000\008\008"; sparse false;
    assert (rejects (fun () -> sparse true));
    write "\006\006\011\000\008\008";
    assert (rejects (fun () -> sparse false));
    write "\005\005\000\000\007\007";
    assert (rejects (fun () -> sparse false)))

let () = match Array.to_list Sys.argv with
  | [_] -> test (); print_endline "generic/072 and /074: exact sparse images; wrong EOF, hole bytes and generation rejected"
  | [_; "size"; support; bytes] ->
      if not (check_size (bool_of_string support) (int_of_string bytes)) then failwith "invalid race EOF"
  | [_; "race"; support; bytes; path] -> verify_race (bool_of_string support) (int_of_string bytes) path
  | [_; "fstest"; mapped; sparse; pairs; bs; round; child; index; path] ->
      verify_fstest (bool_of_string mapped) (bool_of_string sparse) (int_of_string pairs)
        (int_of_string bs) (int_of_string round) (int_of_string child) (int_of_string index) path
  | _ -> failwith "expected size, race or fstest observation"
