(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Dbrecords_oracle
let bad msg = failwith ("invalid generic/010 trace: " ^ msg)
let verify file =
  let f = open_in_bin file in
  Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    if LargeFile.in_channel_length f > 11000000L then bad "size";
    let tag c = if input_char f <> c then bad ("expected " ^ String.make 1 c) in
    let key () = let hi = input_byte f in hi * 256 + input_byte f in
    let db = ref [] and mismatch = ref None in
    let fail fmt = Printf.ksprintf (fun s -> if !mismatch=None then mismatch := Some s) fmt in
    if really_input_string f 4 <> "DB01" then bad "header";
    for _i=1 to 1000 do
      tag 'P'; let k=key () in
      let fresh=match input_char f with '+' -> true | '=' -> false | _ -> bad "insert result" in
      let expected,next=insert k (really_input_string f 976) !db in
      if fresh<>expected then fail "wrong insert result for key %d" k;
      db := next
    done;
    tag 'O'; let keys=order !db in
    for pass=1 to 5 do List.iter (fun phase ->
      for i=0 to 999 do
        tag phase; let k=key () in
        let data=match input_char f with '+' -> Some (really_input_string f 976)
          | '!' -> None | _ -> bad "fetch result" in
        if phase='S' && slot keys i <> Some k then fail "pass %d sequential slot %d: unexpected key %d" pass i k;
        if not (read_ok String.equal !db k data) then fail "pass %d lookup %c%d: record mismatch for key %d" pass phase i k
      done) ['S';'R'] done;
    tag 'Z'; (match input_char f with _ -> bad "trailing bytes" | exception End_of_file -> ());
    match !mismatch with None -> () | Some msg -> prerr_endline msg; exit 1)
let () = try if Array.length Sys.argv <> 2 then bad "usage: tidefs-check-dbrecords TRACE"; verify Sys.argv.(1)
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | End_of_file -> prerr_endline "incomplete generic/010 trace"; exit 2
