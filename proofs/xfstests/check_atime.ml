(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Atime_oracle
let path = function
  | "dir1/file1" -> File1 | "dir1/file1_renamed" -> Renamed | "dir2" -> Dir2
  | "dir2/file2" -> File2 | "dir2/file3" -> File3 | _ -> failwith "unknown stat path"
(* stat is run with LC_ALL=C TZ=UTC0. Keep nanoseconds as text, not float. *)
let timestamp s =
  let shape = "####-##-## ##:##:##.######### +0000" in
  if String.length s <> String.length shape then failwith "invalid stat timestamp";
  String.iteri (fun i x -> if not (if x='#' then s.[i]>='0' && s.[i]<='9' else s.[i]=x)
    then failwith "invalid stat timestamp") shape;
  let digits off len = int_of_string (String.sub s off len) in
  let year = digits 0 4 and month = digits 5 2 and day = digits 8 2 in
  let days = match month with
    | 2 when year mod 4 = 0 && (year mod 100 <> 0 || year mod 400 = 0) -> 29
    | 2 -> 28 | 4 | 6 | 9 | 11 -> 30 | 1 | 3 | 5 | 7 | 8 | 10 | 12 -> 31 | _ -> 0 in
  if day < 1 || day > days || digits 11 2 > 23 || digits 14 2 > 59 || digits 17 2 > 59 then
    failwith "invalid UTC stat date or time";
  s
let invalid () = failwith "missing or inconsistent scratch mount evidence"
let token s = s <> "" && String.for_all (function 'a'..'z'|'A'..'Z'|'0'..'9'|'_'|'-'|'.'|'/' -> true | _ -> false) s
let phase = function "rel-rw" -> RelRW | "nodi-rw" -> NodiRW | "no-rw" -> NoRW
  | "strict-rw" -> StrictRW | "strict-ro" -> StrictRO | "no-ro" -> NoRO | _ -> invalid ()
let decode expected_fs expected_src line = match String.split_on_char '\t' line with
  | [fs;src;mode;p;fields] when fs = expected_fs && src = expected_src -> (match String.split_on_char ';' fields with
    | [a;m;c] -> phase mode,(path p, {access=timestamp a; modify=timestamp m; change=timestamp c})
    | _ -> failwith "expected three timestamps")
  | _ -> failwith "wrong scratch source or malformed stat record"
let verify trace fs src =
  if not (List.mem fs ["fuse";"tidefs"] && token src) then invalid ();
  let f = open_in_bin trace in
  let accesses,samples = Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    let bytes = LargeFile.in_channel_length f in
    if bytes = 0L || bytes > 8192L then failwith "empty or oversized stat trace";
    LargeFile.seek_in f (Int64.pred bytes);
    if input_char f <> '\n' then failwith "unterminated final stat record";
    seek_in f 0;
    (* Bind command completion to the next stat site; the extracted oracle
       owns the expected order, paths, and mount phases. *)
    let rec read n accesses samples = match input_line f with
      | line -> (match String.split_on_char '\t' line with
        | ["access";cmd;p] ->
          let op = match cmd with "cat" -> ReadFile (path p) | "ls" -> ListDir (path p)
            | _ -> failwith "unknown scratch access" in
          read n ((n,op)::accesses) samples
        | _ -> read (n+1) accesses (decode fs src line :: samples))
      | exception End_of_file -> List.rev accesses, List.rev samples in
    read 1 [] []) in
  let modes,values = List.split samples in
  match on_scratch String.equal accesses modes values with
  | Match -> ()
  | FieldMismatch -> prerr_endline "generic/003: observed timestamp changes differ from model"; exit 1
  | Incomplete when matched_under_no_ro String.equal accesses modes values ->
      prerr_endline "generic/003: all timestamp comparisons matched, but the final mount was ro,noatime, not ro,strictatime"; exit 3
  | Incomplete -> failwith "generic/003: wrong scratch policy or incomplete access/stat sequence"
let () = try match Array.to_list Sys.argv with
  | [_;trace;fs;src] -> verify trace fs src
  | _ -> failwith "usage: tidefs-check-atime TRACE FSTYP SCRATCH_DEV"
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
