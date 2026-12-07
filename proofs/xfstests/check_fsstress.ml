(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Fsstress_oracle
let bad msg = failwith ("invalid generic/013 trace: " ^ msg)
let nat cap s = match int_of_string_opt s with Some n when n>=0 && n<=cap && string_of_int n=s -> n | _ -> bad "integer"
let pid s = let p=nat 2147483647 s in if p=0 then bad "PID" else p
let u64 s =
  let n=String.length s in
  if n=0 || (n>1 && s.[0]='0') || n>20 || (n=20 && s>"18446744073709551615") ||
     not (String.for_all (fun c -> c>='0' && c<='9') s) then bad "device or inode";
  s
let verify file =
  let f=open_in_bin file in
  Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    let size = LargeFile.in_channel_length f in
    if size=0L || size>16384L then bad "size";
    LargeFile.seek_in f (Int64.pred size);
    if input_char f <> '\n' then bad "unterminated record";
    seek_in f 0;
    let next () = String.split_on_char ' ' (input_line f) in
    let mismatch=ref None in
    List.iteri (fun phase (n,restricted) ->
      if next () <> ["begin";string_of_int n;"1000";"1";(if restricted then "0" else "1");"0";"0"] then bad "profile";
      let names=Hashtbl.create n in
      let identity d i = let key=u64 d,u64 i in match Hashtbl.find_opt names key with Some x->x
        | None -> let x=Hashtbl.length names in Hashtbl.add names key x; x in
      let ids=ref [] and ws=ref [] and waits=ref [] in
      let join p outcome =
        if List.length !ids<>n then bad "join before launch loop finished";
        waits:=(pid p,outcome)::!waits in
      let rec events () = if List.length !waits=n then () else match next () with
        | ["launch";p] -> ids:=pid p::!ids; events ()
        | ["work";s;p;d;i;a;b] ->
            let slot=nat 19 s and pid=pid p in
            (* A child can report before its own launch is logged, but not
               before the parent logs earlier slots or after its own wait. *)
            if slot>List.length !ids || List.mem_assoc pid !waits then bad "work order";
            ws:={slot;pid;root=identity d i;named=nat 100000 a;other=nat 100000 b}::!ws; events ()
        | ["join";p;"exit";c] -> join p (Exited (nat 255 c)); events ()
        | ["join";p;"signal";c] -> join p (Signaled (nat 255 c)); events ()
        | _ -> bad "expected worker record" in
      events ();
      let roots = List.init n (fun slot -> match next () with
        | ["root";s;d;i] when nat 19 s=slot -> Some (identity d i)
        | ["absent";s] when nat 19 s=slot -> None
        | _ -> bad "expected final directory observation") in
      if next ()<>["end"] || List.length !ws<>n then bad "incomplete run";
      if !mismatch=None && not (accepts n 1000 restricted (List.rev !ids) roots !ws !waits) then
        mismatch:=Some (Printf.sprintf "fsstress run %d: unexpected worker, operation count, wait status or directory identity" (phase+1))) row;
    (match input_char f with _ -> bad "trailing data" | exception End_of_file -> ());
    match !mismatch with None -> () | Some msg -> prerr_endline msg; exit 1)
let () = try if Array.length Sys.argv<>2 then bad "usage: tidefs-check-fsstress TRACE"; verify Sys.argv.(1)
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | End_of_file -> prerr_endline "incomplete generic/013 trace"; exit 2
