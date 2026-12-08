(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Crash_ranges

let size s =
  let n = int_of_string s in
  if n < 0 || n > 65536 then failwith "invalid size" else n

let capture () =
  let rec read n acc = match input_char stdin with
    | ch when n < 65536 -> read (n + 1) (Char.code ch :: acc)
    | _ -> failwith "oversized observation"
    | exception End_of_file -> List.rev acc
  in read 0 []

let exact clears data =
  let f = range_image clears 65536 4096 in
  let rec check i = function
    | [] -> i = f.eof
    | b :: rest -> read f i = Some b && check (i + 1) rest
  in check 0 data

let selftest () =
  assert (no_foreign_bytes 1 None && no_foreign_bytes 1 (Some [0;1;0]));
  assert (not (no_foreign_bytes 1 (Some [0;205;1])));
  assert (not (durable_dense 3 None));
  assert (durable_dense 3 (Some [255;255;255]));
  assert (not (durable_dense 3 (Some [255;0;255])));
  assert (not (durable_dense 3 (Some [255;255])));
  assert (covered None && covered (Some (0, [])));
  assert (covered (Some (8, [{start=0;width=4;class0=Data};{start=4;width=4;class0=Unwritten}])));
  assert (not (covered (Some (8, [{start=0;width=4;class0=Data};{start=4;width=4;class0=Hole}]))));
  assert (not (covered (Some (8, [{start=0;width=4;class0=Data}]))));
  assert (not (covered (Some (8, []))));
  print_endline "crash ranges: foreign bytes, dense-image gaps and truncated extent evidence rejected";
  true

let () =
  let ok = match Array.to_list Sys.argv with
    | [_] -> selftest ()
    | [_; "absence"] -> no_foreign_bytes 1 None
    | [_; "unsynced"] -> no_foreign_bytes 1 (Some (capture ()))
    | [_; "reserve"] -> exact false (capture ())
    | [_; "clear"] -> exact true (capture ())
    | [_; "dense"; n] -> durable_dense (size n) (Some (capture ()))
    | _ -> failwith "unknown recovery observation"
  in
  if not ok then (prerr_endline "recovered image disagrees with model"; exit 1)
