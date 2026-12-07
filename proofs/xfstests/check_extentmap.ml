(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Extentmap_oracle
let bad msg = failwith ("invalid generic/009 observation: " ^ msg)
let nat cap s = match int_of_string_opt s with
  | Some n when n >= 0 && n <= cap && string_of_int n = s -> n | _ -> bad "integer"
let read_number f tag = match String.split_on_char ' ' (input_line f) with
  | [t;n] when t=tag -> nat max_int n | _ -> bad ("expected " ^ tag)
let bounds s =
  let n = String.length s in
  if n < 7 || s.[0] <> '[' || String.sub s (n-2) 2 <> "]:" then bad "sector range";
  match String.split_on_char '.' (String.sub s 1 (n-3)) with
  | [lo;"";hi] -> nat max_int lo, nat max_int hi | _ -> bad "sector bounds"
let mapped_kind s =
  (* FIEMAP_EXTENT_UNWRITTEN is a bit in a Linux __u32. Other flags can
     occupy the same hex digit, so matching the literal digit 8 is wrong. *)
  let n = String.length s in
  if n < 3 || n > 10 || not (String.starts_with ~prefix:"0x" s) ||
     not (String.for_all (function '0'..'9' | 'a'..'f' | 'A'..'F' -> true | _ -> false)
            (String.sub s 2 (n-2))) then bad "FIEMAP flag word";
  if Int64.logand (Int64.of_string s) 0x800L <> 0L then Unwritten else Data
let verify file mount =
  let f = open_in_bin file in
  Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    let bytes = LargeFile.in_channel_length f in
    if bytes = 0L || bytes > 2097152L then bad "trace size";
    LargeFile.seek_in f (Int64.pred bytes);
    if input_char f <> '\n' then bad "unterminated final record";
    seek_in f 0;
    let block = read_number f "fiemap32" in
    if block < 512 || block > 65536 || block mod 512 <> 0 then bad "block size outside profile";
    let mismatch = ref None in
    let check pass number expected =
      if input_line f <> "map" then bad "expected map";
      let sectors = List.length expected in
      let size = sectors*512 in
      (* xfs_io numbers printed holes and extents together, starting at zero
         for each invocation. Check the stream before judging its geometry. *)
      let rec read next acc = match String.split_on_char ' ' (input_line f) with
        | [line] when line = mount ->
          let eof = read_number f "end" in
          if next = 0 && eof <> 0 then bad "no FIEMAP records for nonempty file";
          List.rev acc, eof
        | idx::range::fields when String.ends_with ~suffix:":" idx ->
          if idx <> string_of_int next ^ ":" then
            bad (Printf.sprintf "pass %d case %d: expected FIEMAP record %d, saw %s" pass number next idx);
          let lo,hi = bounds range in
          let k = match fields with ["hole"] -> Hole | ["mapped";flags] -> mapped_kind flags | _ -> bad "extent class or flags" in
          (* Allocation past EOF is not file data. Clip before converting the
             inclusive endpoint to an exclusive one, avoiding overflow. *)
          let acc = if lo > hi then {start=0;width=0;class0=k}::acc
            else if lo >= sectors then acc
            else {start=lo;width=min hi (sectors-1)-lo+1;class0=k}::acc in
          read (next+1) acc
        | _ -> bad "extent record" in
      let spans,eof = read 0 [] in
      if !mismatch = None then begin
        let reason = if eof <> size then Some (Printf.sprintf "EOF %d, expected %d" eof size)
          else if not (accepts expected spans) then Some "logical spans do not cover the expected sector classes exactly"
          else None in
        Option.iter (fun why -> mismatch := Some (Printf.sprintf "pass %d case %d: %s" pass number why)) reason
      end in
    List.iteri (fun p phase -> List.iteri (fun c -> check (p+1) (c+1)) phase) (sector_plan (block/512));
    if input_line f <> "producers-ok" then bad "missing xfs_io completion";
    (match input_char f with _ -> bad "extra map" | exception End_of_file -> ());
    match !mismatch with None -> () | Some msg -> prerr_endline msg; exit 1)
let () = try match Array.to_list Sys.argv with
  | [_;file;fs;source;target] when (fs = "fuse" || fs = "tidefs") && source <> "" && target <> "" ->
    verify file (String.concat "\t" ["mount";fs;source;target])
  | _ -> bad "usage: tidefs-check-extentmap TRACE FSTYP TEST_DEV TEST_DIR"
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | End_of_file -> prerr_endline "incomplete generic/009 map trace"; exit 2
