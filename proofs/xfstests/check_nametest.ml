(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Nametest_oracle
let bad msg = failwith ("invalid nametest trace: " ^ msg)
let key s = match String.split_on_char '.' s with
  | ["nametest";n] -> (match int_of_string_opt n with Some k when k >= 1 && k <= 100 && string_of_int k = n -> k
    | _ -> bad "name number") | _ -> bad "name"
(* The VM invokes the installed SUITE/src binary. Use the same reference as
   upstream check, never the counts claimed by the trace under examination. *)
let reference_path name =
  let suite = Filename.dirname (Filename.dirname Sys.executable_name) in
  Filename.concat (Filename.concat suite "tests/generic") name
let with_input path fn =
  let f = open_in_bin path in
  Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () -> fn f)
let reference () =
  let fail () = failwith "invalid generic/007 reference summary" in
  let lines = with_input (reference_path "007.out") (fun f ->
    if in_channel_length f > 8192 then fail ();
    let rec read acc = match input_line f with s -> read (s::acc) | exception End_of_file -> acc in read []) in
  let count s = match int_of_string_opt s with
    | Some n when n >= 0 && n <= 100000 && string_of_int n = s -> n | _ -> fail () in
  let words s = List.filter ((<>) "") (String.split_on_char ' ' s) in
  let pair label errno line = match words line with
    | tag::a::"OK,"::b::err::_ when tag = label ^ ":" && err = errno ->
        let a,b = count a,count b in let sum = a+b in
        let pct = if sum = 0 then 0 else b*100/sum in
        if line <> Printf.sprintf "%s: %6d OK, %6d %s  (%6d total, %2d%% %s)" label a b errno sum pct errno then fail ();
        a,b
    | _ -> fail () in
  match lines with cleanup::""::total::lookups::removes::creates::_ ->
    let c,e = pair "creates" "EEXIST" creates and u,m = pair "removes" "ENOENT" removes
    and l,n = pair "lookups" "ENOENT" lookups in
    let d = match words cleanup with ["cleanup:";d;"removes"] -> count d | _ -> fail () in
    let ok = c+u+l and refused = e+m+n in
    if ok+refused <> 100000 || d > 100 || c-u <> d ||
       total <> Printf.sprintf "total  : %6d OK, %6d w/error (%6d total, %2d%% w/error)" ok refused 100000 (refused/1000)
    then fail ();
    {c;e;u;m;l;n},d
  | _ -> fail ()
(* This file is installed beside the golden output, never taken from the run.
   The package build pins its SHA-256 against the independently generated plan. *)
let read_attempt f = match String.split_on_char ' ' (input_line f) with
  | [op;name] -> (match op with "C" -> Create | "U" -> Unlink | "L" -> Stat
                               | _ -> bad "reference operation"), key name
  | _ -> bad "reference attempt"
let verify file =
  let expected,cleanup_count = reference () in
  with_input (reference_path "007.choices") (fun plan -> with_input file (fun f ->
    let plan_size = in_channel_length plan in
    if plan_size = 0 || plan_size > 2000000 then bad "reference size";
    seek_in plan (plan_size - 1);
    if input_char plan <> '\n' then bad "unterminated reference attempt";
    seek_in plan 0;
    let size = LargeFile.in_channel_length f in
    if size = 0L || size > 5000000L then bad "size";
    LargeFile.seek_in f (Int64.pred size);
    if input_char f <> '\n' then bad "unterminated record";
    seek_in f 0;
    (* Equality only: intern full unsigned 64-bit decimal values, not OCaml ints. *)
    let ids = Hashtbl.create 128 in
    let ino s = let n = String.length s in
      if n = 0 || n > 20 || (n > 1 && s.[0] = '0') || (n = 20 && s > "18446744073709551615") ||
         not (String.for_all (fun c -> c >= '0' && c <= '9') s) then bad "inode";
      match Hashtbl.find_opt ids s with Some i -> i | None ->
        let i = Hashtbl.length ids in Hashtbl.add ids s i; i in
    let state = ref [] and mismatch = ref None in
    let step i event = if !mismatch = None then match advance !state event with
      | Some d -> state := d | None -> mismatch := Some (Printf.sprintf "operation %d violates namespace model" i) in
    let event fields = match fields with
      | [tag;name;v] -> let k = key name in (match tag,v with
        | "C",_ -> New (k,ino v) | "L",_ -> Found (k,ino v)
        | "E","0" -> ExistsAlready k | "M","0" -> MissingName (UnlinkMiss,k)
        | "N","0" -> MissingName (StatMiss,k)
        | "U","0" -> Removed k | "X","0" -> Unexpected
        | _ -> bad "operation") | _ -> bad "fields" in
    let counts = ref zero in
    let wrong_attempt = ref None and planned_live = ref [] in
    for i=1 to 100000 do
      let line = input_line f and want = read_attempt plan in
      planned_live := mark_live !planned_live want;
      let report = match String.split_on_char ' ' line with
        | ["K";name;err] -> (match int_of_string_opt err with
          | Some n when n>=1 && n<=4095 && string_of_int n=err ->
              CloseFailed (key name,n)
          | _ -> bad "close errno")
        | fields -> Plain (event fields) in
      if !wrong_attempt = None && not (same_report want report) then wrong_attempt := Some i;
      (match report with CloseFailed (_,n) when !mismatch=None ->
          mismatch := Some (Printf.sprintf "operation %d: close errno %d" i n)
        | _ -> ());
      let ev = model_event report in
      counts := bump !counts ev; step i ev
    done;
    (match input_line plan with _ -> bad "extra reference attempts" | exception End_of_file -> ());
    (match !wrong_attempt with Some i -> bad (Printf.sprintf "wrong or unidentifiable seed-1 attempt at operation %d" i) | None -> ());
    if input_line f <> "cleanup" then bad "phase";
    let targets = cleanup_targets !planned_live in
    if List.length targets <> cleanup_count then bad "reference cleanup count";
    List.iteri (fun i target -> match String.split_on_char ' ' (input_line f) with
      | [("D" | "X") as tag;name;"0"] when key name = target ->
          step (100001+i) (if tag = "D" then Removed target else Unexpected)
      | _ -> bad (Printf.sprintf "expected cleanup attempt %d on nametest.%d" (i+1) target)) targets;
    (match input_line f with
     | ("end empty" | "end residue") as ending ->
         if !mismatch = None && (!state <> [] || ending = "end residue") then mismatch := Some "cleanup left live names"
     | _ -> bad "expected cleanup footer");
    (match input_line f with _ -> bad "trailing records" | exception End_of_file -> ());
    match !mismatch with
    | Some msg -> prerr_endline msg; exit 1
    | None -> if !counts <> expected then
        bad "history totals do not match generic/007.out"))
let () = try if Array.length Sys.argv <> 2 then bad "usage: tidefs-check-nametest TRACE";
  verify Sys.argv.(1)
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | End_of_file -> prerr_endline "incomplete nametest trace"; exit 2
