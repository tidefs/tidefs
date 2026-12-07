(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Symlink_oracle
module U = Unix
let width = 50
let names = query width
let text = function Depth 0 -> "empty_file" | Depth n -> Printf.sprintf "symlink_%02d" (n-1)
  | Self -> "symlink_self" | Absent -> failwith "absent name has no path"
let expected_target p = match layout width 0 p with Link q -> text q | _ -> assert false

(* Read-only probe of the row's single-process fixture, before cleanup. No
   inference from touch's exit status, translated stderr or file contents. *)
let capture root =
  let path p = Filename.concat root (text p) in
  let head = U.lstat (path (Depth 0)) in
  if head.st_kind <> U.S_REG then failwith "empty_file is not a regular file";
  List.iter (fun p ->
    let target = try U.readlink (path p) with U.Unix_error _ -> "<unreadable>" in
    let outcome = try
      let s = U.stat (path p) in
      if s.st_kind = U.S_REG && s.st_dev = head.st_dev && s.st_ino = head.st_ino
      then "head" else "wrong-inode"
    with U.Unix_error (U.ELOOP,_,_) -> "ELOOP" | U.Unix_error (U.ENOENT,_,_) -> "ENOENT"
       | U.Unix_error (_,_,_) -> "other-error" in
    (* Untrusted readlink bytes must never introduce additional records. *)
    Printf.printf "%s\t%s\t%s\n" (text p)
      (if target = expected_target p then target else "<wrong-target>") outcome) names

exception Mismatch of string
let verify file =
  let f = open_in_bin file in
  let seen = Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    let length = LargeFile.in_channel_length f in
    if length > 8192L then failwith "oversized symlink trace";
    if length = 0L then raise End_of_file;
    LargeFile.seek_in f (Int64.pred length);
    if input_char f <> '\n' then failwith "unterminated symlink record";
    seek_in f 0;
    let observations = List.map (fun p ->
      match String.split_on_char '\t' (input_line f) with
      | [key;dst;value] when key = text p ->
          let result = match value with "head" -> Hit 0 | "wrong-inode" -> Hit 1 | "ELOOP" -> Eloop
             | "ENOENT" -> Noent | "other-error" -> Other | _ -> failwith "unknown lookup result" in
          if dst = "<wrong-target>" then Other
          else if dst = expected_target p then result else failwith "unknown target encoding"
      | _ -> failwith ("wrong or missing symlink record: " ^ text p)) names in
    match input_line f with _ -> failwith "extra symlink record"
    | exception End_of_file -> observations) in
  if not (accepts width 0 seen) then raise (Mismatch "symlink targets or lookups disagree with the model")

let () = try match Array.to_list Sys.argv with
  | [_;"--capture";dir] -> capture dir
  | [_;file] -> verify file
  | _ -> failwith "usage: tidefs-check-symlinks [--capture DIR | TRACE]"
with Mismatch msg -> prerr_endline msg; exit 1
   | Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | End_of_file -> prerr_endline "incomplete symlink trace"; exit 2
   | U.Unix_error (e,op,path) -> Printf.eprintf "%s %s: %s\n" op path (U.error_message e); exit 2
