(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Zerorange_oracle
let bad msg = failwith ("invalid zero-range observation: " ^ msg)
let nat cap s = match int_of_string_opt s with
  | Some i when i >= 0 && i <= cap && string_of_int i = s -> i
  | _ -> bad "integer"
let cap = 262144 (* > largest expected EOF; over-bound snapshots are inconclusive *)
type name_state = Same_file | Missing_path | Nonregular_path
external name_state : Unix.file_descr -> string -> name_state = "tidefs_zerorange_name_state"
let capture b cmd rc path trace =
  let off,len = match String.split_on_char ' ' cmd with
    | ["fzero";o;l] -> nat cap o,nat cap l | _ -> bad "fzero arguments" in
  let call = Fallocate_receipt.observed_call trace path ["FALLOC_FL_ZERO_RANGE"] off len in
  (* stdin is the file held by the row while xfs_io operated on it. Do not
     reopen the test pathname: a byte-perfect replacement is not evidence. *)
  let state,data = match name_state Unix.stdin path with
    | Missing_path -> "missing","" | Nonregular_path -> "nonregular",""
    | Same_file ->
        let size = (Unix.LargeFile.fstat Unix.stdin).st_size in
        if size < 0L || size > Int64.of_int cap then bad "size";
        LargeFile.seek_in stdin 0L;
        let data = really_input_string stdin (Int64.to_int size) in
        (match input_char stdin with _ -> bad "changed size" | exception End_of_file -> ());
        if name_state Unix.stdin path <> Same_file then bad "file changed during capture";
        "regular " ^ string_of_int (String.length data),data in
  Printf.printf "call64 %d %d %d %d %s %s\n" (nat cap b) off len (nat 255 rc) call state;
  output_string stdout data; output_char stdout '\n'; flush stdout
let verify mount trace =
  let f = open_in_bin trace in
  Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    if LargeFile.in_channel_length f > 9500000L then bad "oversized trace";
    let mismatch = ref None in
    List.iter (fun (b,(off,len)) ->
      if input_line f <> mount then bad "case not bound to the configured test mount";
      match String.split_on_char ' ' (input_line f) with
      | "call64"::bs::o::l::r::call::fields when nat cap bs=b && nat cap o=off && nat cap l=len ->
          let rc = nat 255 r in
          if call <> "ok" && not (Fallocate_receipt.errno_name call) then bad "invalid fallocate status";
          let snapshot = match fields with
            | ["missing"] -> Missing | ["nonregular"] -> Nonregular
            | ["regular";n] -> let size = nat cap n in let data = really_input_string f size in
                               Bytes (size,fun i -> Char.code data.[i])
            | _ -> bad "missing or invalid file state" in
          if input_char f <> '\n' then bad "missing record delimiter";
          let expected = zero (fixture b) off len in
          if !mismatch = None && (call <> "ok" || not (accepts expected rc snapshot)) then begin
            let fail why = mismatch := Some (Printf.sprintf "block=%d fzero %d %d: %s" b off len why) in
            if call <> "ok" then fail ("fallocate returned " ^ call)
            else if rc <> 0 then fail (Printf.sprintf "xfs_io exited %d" rc)
            else match snapshot with
              | Missing -> fail "test file disappeared"
              | Nonregular -> fail "test path is not a regular file"
              | Bytes (size,_) when size <> expected.eof -> fail (Printf.sprintf "EOF %d, expected %d" size expected.eof)
              | Bytes (size,observed) ->
                let i = ref 0 in
                while !i < size && observed !i = expected.byte !i do incr i done;
                fail (Printf.sprintf "byte mismatch at offset %d" !i)
          end
      | _ -> bad "missing or out-of-order case") plan;
    (match input_char f with _ -> bad "trailing data" | exception End_of_file -> ());
    match !mismatch with None -> () | Some msg -> prerr_endline msg; exit 1)
let () = try match Array.to_list Sys.argv with
  | [_;"--capture-held";b;cmd;rc;path;calls] -> capture b cmd rc path calls
  | [_;trace;fs;source;target] when (fs = "fuse" || fs = "tidefs") && source <> "" && target <> "" ->
      verify (String.concat "\t" ["mount";fs;source;target]) trace
  | _ -> bad "usage: tidefs-check-zerorange [--capture-held BLOCK COMMAND RC FILE SYSCALL_TRACE < OPEN_FILE | TRACE FSTYP TEST_DEV TEST_DIR]"
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | Unix.Unix_error (err,op,path) -> Printf.eprintf "%s %s: %s\n" op path (Unix.error_message err); exit 2
   | End_of_file -> prerr_endline "incomplete zero-range snapshot"; exit 2
