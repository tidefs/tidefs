(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Sync_recovery

let size s =
  let n = int_of_string s in
  if n < 0 || n > 10485760 then failwith "invalid size" else n

let check_stream prefix eof =
  if prefix > eof then false else
  let buffer = Bytes.create 16384 in
  let rec check offset =
    if offset = eof then input stdin buffer 0 1 = 0 else
    let n = input stdin buffer 0 (min (Bytes.length buffer) (eof - offset)) in
    n > 0 && pattern_bytes prefix offset
      (List.init n (fun i -> Char.code (Bytes.get buffer i))) && check (offset + n)
  in check 0

let selftest () =
  assert (volume_receipt true true && not (volume_receipt false true || volume_receipt true false));
  let sparse = [{start=0;width=4;class0=Data};{start=4;width=4;class0=Hole}] in
  let hole = [{start=0;width=8;class0=Hole}] in
  assert (optional_extent None && optional_extent (Some (0, [])));
  assert (optional_extent (Some (8, sparse)) && required_extent 8 (Some (8, sparse)));
  assert (not (required_extent 8 None || required_extent 7 (Some (8, sparse))));
  assert (not (required_extent 8 (Some (8, [])) || optional_extent (Some (8, hole))));
  assert (not (optional_extent (Some (8, List.tl sparse))));
  assert (pattern_bytes 4 3 [255;0;0] && not (pattern_bytes 4 3 [0;255;0]));
  print_endline "sync recovery: sparse tails accepted; missing required files, all-hole maps and wrong bytes rejected";
  true

let () =
  let ok = match Array.to_list Sys.argv with
    | [_] -> selftest ()
    | [_; "bytes"; prefix; eof] -> check_stream (size prefix) (size eof)
    | _ -> failwith "unknown recovery observation"
  in
  if not ok then (prerr_endline "recovered image disagrees with model"; exit 1)
