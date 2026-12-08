(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Shift_roundtrip

let emit cells =
  List.iter (function None -> print_char '-' | Some tag -> Printf.printf "%02x" tag) cells;
  print_newline ()

let () =
  match Array.to_list Sys.argv with
  | [_; "plan"] ->
      emit original;
      List.iter2 (fun (op, offset) after ->
          Printf.printf "%s\t%d\t" (match op with Insert -> "insert" | Collapse -> "collapse") offset;
          emit after) schedule observations
  | [_; "extent-window"] ->
      List.iter (fun count -> if acceptable_extents count then Printf.printf "%d\n" count)
        (List.init 102 Fun.id)
  | _ -> failwith "expected plan or extent-window"
