(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Collapse_oracle
let unit_bytes = 65536
let bound = 6 * unit_bytes
let bad msg = failwith ("invalid generic/012 observation: " ^ msg)
let nat cap s = match int_of_string_opt s with
  | Some n when n>=0 && n<=cap && string_of_int n=s -> n | _ -> bad "integer"
let range cmd p n = Printf.sprintf "%s %d %d" cmd (p*unit_bytes) (n*unit_bytes)
let plain cmd = cmd, None
let allocation name modes p n = range name p n, Some (modes,p*unit_bytes,n*unit_bytes)
let commands g = function
  | Write (p,n) -> List.init n (fun j -> let i=p+j in plain (range (Printf.sprintf "pwrite -S 0x%02x" (tag g i)) i 1))
  | Reserve (p,n) -> [allocation "falloc" ["0"] p n]
  | Punch (p,n) -> [allocation "fpunch" ["FALLOC_FL_PUNCH_HOLE";"FALLOC_FL_KEEP_SIZE"] p n]
  | Sync -> [plain "fsync"]
let phases g s =
  (plain (Printf.sprintf "truncate %d" (5*unit_bytes)) :: List.concat_map (commands g) s.setup,
   [allocation "fcollapse" ["FALLOC_FL_COLLAPSE_RANGE"] s.offset s.amount])
let run argv =
  let pid=Unix.create_process argv.(0) argv Unix.stdin Unix.stderr Unix.stderr in
  let rec wait () = try snd (Unix.waitpid [] pid) with Unix.Unix_error(Unix.EINTR,_,_) -> wait () in
  match wait () with Unix.WEXITED n -> n | _ -> bad "command did not exit normally"
let run_phase tracer tool path note cmds =
  List.fold_left (fun (rc,calls) (cmd,call) ->
    let argv = [|tool;"-c";cmd;"/proc/self/fd/0"|] in
    match call with
    | None -> (if rc=0 then run argv else rc), calls
    | Some _ when rc<>0 -> rc, "skipped"::calls
    | Some (modes,off,len) ->
        (* Repeated cuts use identical arguments; never reuse an earlier receipt. *)
        Unix.truncate note 0;
        let rc = run (Array.append [|tracer;"-qq";"-y";"-e";"trace=fallocate";"-o";note|] argv) in
        let status = Fallocate_receipt.observed_call note path modes off len in
        rc, status::calls) (0,[]) cmds
let snapshot g phase (rc,rev_calls) =
  ignore (Unix.lseek Unix.stdin 0 Unix.SEEK_SET);
  let f=Unix.in_channel_of_descr (Unix.dup ~cloexec:true Unix.stdin) in
  let data=Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    let size=LargeFile.in_channel_length f in
    if size<0L || size>Int64.of_int bound then bad "snapshot bound";
    let bytes=really_input_string f (Int64.to_int size) in
    match input_char f with _ -> bad "file changed during read" | exception End_of_file -> bytes) in
  let calls = match List.rev rev_calls with [] -> "-" | xs -> String.concat "," xs in
  Printf.printf "%d %s %d %s %d\n" g phase rc calls (String.length data); output_string stdout data; output_char stdout '\n'
let capture tracer tool path =
  if (Unix.fstat Unix.stdin).st_kind <> Unix.S_REG then bad "expected held regular file";
  let note = Filename.temp_file "collapse-call-" ".trace" in
  Fun.protect ~finally:(fun () -> Sys.remove note) (fun () ->
    List.iteri (fun g s ->
      let prep,cut = phases g s in
      snapshot g "before" (run_phase tracer tool path note prep);
      snapshot g "after" (run_phase tracer tool path note cut)) plan);
  print_endline "done"
let verify mount file =
  let f=open_in_bin file in
  Fun.protect ~finally:(fun () -> close_in_noerr f) (fun () ->
    if LargeFile.in_channel_length f > 11500000L then bad "trace size";
    if input_line f <> mount then bad "fixture was not on the configured test mount";
    let mismatch=ref None in
    let check g phase cmds wanted = match String.split_on_char ' ' (input_line f) with
      | [id;label;r;statuses;n] when nat 13 id=g && label=phase ->
        let rc=nat 255 r and size=nat bound n in
        let calls = if statuses="-" then [] else String.split_on_char ',' statuses in
        let ops = List.filter_map (fun (cmd,call) -> Option.map (fun _ -> cmd) call) cmds in
        if List.length calls <> List.length ops then bad "missing or extra syscall receipt";
        let skipped = ref false in
        List.iter2 (fun cmd call ->
          if call="skipped" && rc<>0 then skipped := true
          else if !skipped || (call<>"ok" && not (Fallocate_receipt.errno_name call)) then bad "syscall status"
          else if call<>"ok" && !mismatch=None then
            mismatch:=Some (Printf.sprintf "case %d: %s returned %s" (g+1) cmd call)) ops calls;
        let data=really_input_string f size in if input_char f<>'\n' then bad "snapshot delimiter";
        let chunks=List.init ((size+unit_bytes-1)/unit_bytes) (fun i -> let p=i*unit_bytes in
          String.sub data p (min unit_bytes (size-p))) in
        let encode t=String.make unit_bytes (Char.chr t) in
        if !mismatch=None then begin
          if rc<>0 then mismatch:=Some (Printf.sprintf "case %d %s collapse: command exited %d" (g+1) phase rc)
          else if not (matches encode String.equal wanted chunks) then
            mismatch:=Some (Printf.sprintf "case %d %s collapse: wrong image, EOF %d (expected %d)"
              (g+1) phase size (List.length wanted*unit_bytes))
        end
      | _ -> bad "stage or phase" in
    List.iteri (fun g (s,(a,b)) -> let prep,cut = phases g s in
      check g "before" prep a; check g "after" cut b) (List.combine plan expected);
    if input_line f <> "done" then bad "completion";
    (match input_char f with _ -> bad "trailing bytes" | exception End_of_file -> ());
    match !mismatch with None -> () | Some msg -> prerr_endline msg; exit 1)
let () = try match Array.to_list Sys.argv with
  | [_;"--capture-held";tracer;tool;path] -> capture tracer tool path
  | [_;file;fs;source;target] when (fs = "fuse" || fs = "tidefs") && source <> "" && target <> "" ->
      verify (String.concat "\t" ["mount";fs;source;target]) file
  | _ -> bad "usage: tidefs-check-collapse [--capture-held STRACE XFS_IO PATH < FIXTURE | TRACE FSTYP TEST_DEV TEST_DIR]"
with Failure msg | Sys_error msg -> prerr_endline msg; exit 2
   | Unix.Unix_error(e,fn,arg) -> Printf.eprintf "%s %s: %s\n" fn arg (Unix.error_message e); exit 2
   | End_of_file -> prerr_endline "incomplete generic/012 trace"; exit 2
