(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Permname_oracle
let limit = 8192 (* per phase; exceeding this capture bound is inconclusive *)
let valid s = String.length s = 6 && String.for_all (fun c -> c >= 'a' && c <= 'd') s
let capture root =
  List.iter (fun (phase,dir) ->
    let dir = Filename.concat root dir in
    let xs = Sys.readdir dir in
    if Array.length xs > limit then failwith "oversized permname directory";
    Printf.printf "%s %d\n" phase (Array.length xs);
    (* Never interpret a filename, including one containing LF, as framing. *)
    Array.iter (fun s ->
      let key = if valid s then s else "!" in
      (* Never follow a symlink to an otherwise correct regular file. Only
         ENOENT is a completed observation of an absent listed name. *)
      try let st = Unix.LargeFile.lstat (Filename.concat dir s) in
        Printf.printf "%s\t%s\t%s\t%s\n" key
          (if st.st_kind = Unix.S_REG then "reg" else "other")
          (if st.st_size = 0L then "zero" else "nonzero")
          (if st.st_nlink = 1 then "one" else "not-one")
      with Unix.Unix_error (Unix.ENOENT,_,_) -> Printf.printf "%s\tmissing\n" key) xs;
    Printf.printf "end %s\n" phase) ["single","a"; "multi","b"]
let decode s = if s = "!" then [] (* not a six-letter word *)
  else if not (valid s) then failwith "malformed name record"
  else List.init 6 (fun i -> match s.[i] with 'a' -> A | 'b' -> B | 'c' -> C | _ -> D)
let entry line = match String.split_on_char '\t' line with
  | [key;"missing"] -> decode key, Gone
  | [key;("reg"|"other" as kind);("zero"|"nonzero" as size);("one"|"not-one" as links)] ->
      decode key, Present (kind = "reg", size = "zero", links = "one")
  | _ -> failwith "malformed permname object record"
let phase f label =
  let count = match String.split_on_char ' ' (input_line f) with
    | [tag;n] when tag = label -> (match int_of_string_opt n with
      | Some k when k >= 0 && k <= limit && string_of_int k = n -> k
      | _ -> failwith "invalid permname count") | _ -> failwith ("expected phase " ^ label) in
  let names = List.init count (fun _ -> entry (input_line f)) in
  if input_line f <> "end " ^ label then failwith "missing phase terminator";
  names
let verify file =
  let f = open_in_bin file in
  let a,b = Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    let length = LargeFile.in_channel_length f in
    if length > 524288L then failwith "oversized permname trace";
    if length = 0L then raise End_of_file;
    LargeFile.seek_in f (Int64.pred length);
    if input_char f <> '\n' then failwith "unterminated permname trace";
    seek_in f 0;
    let a = phase f "single" in let b = phase f "multi" in
    match input_line f with _ -> failwith "trailing permname records" | exception End_of_file -> a,b) in
  if not (files_row a b) then (
    let phase,xs = if entries_ok a then "four",b else "one",a in
    Printf.eprintf "%s-worker phase: %s\n" phase
      (if List.exists (fun (_,st) -> not (proper st)) xs then "expected empty, singly linked regular files"
       else "missing, repeated or unexpected name"); exit 1)
let () = try match Array.to_list Sys.argv with
  | [_;"--capture";dir] -> capture dir | [_;file] -> verify file
  | _ -> failwith "usage: tidefs-check-permname [--capture DIR | TRACE]"
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | End_of_file -> prerr_endline "incomplete permname trace"; exit 2
   | Unix.Unix_error (e,op,path) -> Printf.eprintf "%s %s: %s\n" op path (Unix.error_message e); exit 2
