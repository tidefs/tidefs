(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Nested_replay

let () =
  match Array.to_list Sys.argv with
  | [_; "065"] ->
      List.iteri (fun phase -> List.iter (fun ((name, ino), links) ->
          match payload_065 ino with
          | Some (size, byte) -> Printf.printf "%d\t%s\t%d\t%d\t%d\t%d\n" phase name ino links size byte
          | None -> Printf.printf "%d\t%s\t%d\t-\t-\t-\n" phase name ino)) images_065
  | [_; "066"] ->
      List.iteri (fun phase -> List.iter (fun (name, value) ->
          Printf.printf "%d\t%s\t%s\n" phase name value)) images_066
  | _ -> failwith "expected 065 or 066"
