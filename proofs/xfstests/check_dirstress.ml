(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Dirstress_oracle
let bad msg = failwith ("invalid generic/011 trace: " ^ msg)
let nat s = match int_of_string_opt s with Some n when n>=0 && n<=2147483647 && string_of_int n=s -> n
  | _ -> bad "integer"
let pid s = let n=nat s in if n=0 then bad "nonpositive PID" else n
let verify file =
  let f=open_in_bin file in
  Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    if LargeFile.in_channel_length f > 8192L then bad "size";
    let next () = String.split_on_char ' ' (input_line f) in
    let mismatch=ref None in
    List.iteri (fun i (n,sharing) ->
      if next () <> ["begin";string_of_int n;string_of_int sharing;"1000"] then bad "wrong run";
      let ids=ref [] and reports=ref [] and joins=ref [] in
      let rec events () = match next () with
        | ["launch";p] -> ids:=pid p :: !ids; events ()
        | ["work";s;p;d;c;m;r] -> reports:={slot=nat s;pid=pid p;directory=nat d;creates=nat c;
                                              scrambles=nat m;sweeps=nat r} :: !reports; events ()
        | ["join";p;how;v] when how="exit" || how="signal" ->
            let code=nat v in
            joins:=(pid p, (if how="exit" then Exited code else Signaled code)) :: !joins; events ()
        | ["end";state] when state="empty" || state="residue" -> state="empty"
        | _ -> bad "unknown record or missing observation" in
      let clean=events () in
      if List.length !ids<>n || List.length !joins<>n || List.length !reports<>n then bad "missing or extra worker records";
      if !mismatch=None && not (accepts n sharing 1000 (List.rev !ids) !reports !joins clean) then
        mismatch:=Some (Printf.sprintf "dirstress run %d: unexpected worker history, wait status or cleanup residue" (i+1))) row;
    (match input_char f with _ -> bad "trailing data" | exception End_of_file -> ());
    match !mismatch with None -> () | Some msg -> prerr_endline msg; exit 1)
let () = try if Array.length Sys.argv<>2 then bad "usage: tidefs-check-dirstress TRACE"; verify Sys.argv.(1)
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | End_of_file -> prerr_endline "incomplete generic/011 trace"; exit 2
