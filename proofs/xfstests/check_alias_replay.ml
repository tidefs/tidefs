(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Alias_replay

let bounded limit s =
  let n = int_of_string s in
  if n < 0 || n > limit then failwith "number outside fixture bounds";
  n

let history = function
  | "baseline" -> Baseline | "040" -> Add | "041" -> Reuse
  | _ -> failwith "unknown alias history"

let receipt line = match String.split_on_char ' ' line with
  | [key; ino; count] ->
      (bounded 4099 key, (bounded max_int ino, bounded 4100 count))
  | _ -> failwith "expected key, inode and link count"

let selftest () =
  assert (keys Add 3000 = List.init 3002 Fun.id);
  assert (keys Reuse 3000 = 0 :: 1 :: List.init 3001 (fun i -> i + 3));
  let n = 4 and ino = 42 in
  let valid = expected Reuse n ino in
  let check = accepts Reuse n ino in
  assert (check valid);
  assert (not (check (List.tl valid)));
  assert (not (check (List.hd valid :: valid)));
  assert (not (check ((2, (ino, 7)) :: valid)));
  assert (not (check ((0, (ino + 1, 7)) :: List.tl valid)));
  assert (not (check ((0, (ino, 6)) :: List.tl valid)));
  print_endline "alias replay: exact pinned names, identities and counts; ghost and missing aliases rejected"

let () = match Array.to_list Sys.argv with
  | [_] -> selftest ()
  | [_; "plan"; row; n] ->
      List.iter (fun (key, present) -> Printf.printf "%d %d\n" key (Bool.to_int present))
        (plan (history row) (bounded 4096 n))
  | [_; "check"; row; n; ino] ->
      let rec read remaining rev = match input_line stdin with
        | line when remaining > 0 -> read (remaining - 1) (receipt line :: rev)
        | _ -> failwith "too many names"
        | exception End_of_file -> List.rev rev
      in
      if not (accepts (history row) (bounded 4096 n) (bounded max_int ino) (read 4100 [])) then
        (prerr_endline "alias names, inode or link count disagree with replay"; exit 1)
  | _ -> failwith "expected plan or check"
