(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Unix
open Cwd_oracle

let name_a = "rename-a"
let name_b = "rename-b"
let payload = "child renamed while parent checks its working directory\n"
let runs = 129

let put fd =
  if single_write_substring fd "+" 0 1 <> 1 then failwith "short pipe write"

let take fd =
  let ready, _, _ = select [fd] [] [] 5.0 in
  let token = Bytes.create 1 in
  if ready = [] then failwith "timed out waiting for rename round";
  if read fd token 0 1 <> 1 || Bytes.get token 0 <> '+' then failwith "missing rename token"

let observe cwd =
  let before = lstat name_a in
  let request_in, request_out = pipe ~cloexec:true () in
  let reply_in, reply_out = pipe ~cloexec:true () in
  match fork () with
  | 0 ->
      close request_out; close reply_in;
      (try
        for i = 0 to runs - 1 do
          take request_in;
          if i mod 2 = 0 then rename name_a name_b else rename name_b name_a;
          put reply_out
        done;
        Unix._exit 0
      with e -> prerr_endline (Printexc.to_string e); Unix._exit 1)
  | child ->
      close request_in; close reply_out;
      let reaped = ref false in
      Fun.protect ~finally:(fun () ->
        close request_out; close reply_in;
        if not !reaped then begin
          (try kill child Sys.sigkill with Unix_error (ESRCH, _, _) -> ());
          ignore (waitpid [] child)
        end) (fun () ->
          let log = ref [] in
          for _ = 1 to runs do
            put request_out;
            let path = getcwd () in
            take reply_in;
            log := Moved :: Observed path :: !log
          done;
          let _, status = waitpid [] child in
          reaped := true;
          if status <> WEXITED 0 then failwith "rename child did not exit successfully";
          let entry name = try Some (lstat name) with Unix_error (ENOENT, _, _) -> None in
          let final, name, after = match entry name_a, entry name_b with
            | Some after, None -> false, name_a, after
            | None, Some after -> true, name_b, after
            | _ -> failwith "rename did not leave exactly one child entry" in
          if (before.st_dev, before.st_ino, before.st_kind) <>
             (after.st_dev, after.st_ino, after.st_kind) then failwith "renames changed child identity";
          let data = open_in_bin name in
          Fun.protect ~finally:(fun () -> close_in data) (fun () ->
            if really_input_string data (String.length payload) <> payload ||
               (try ignore (input_char data); true with End_of_file -> false) then
              failwith "renames changed child bytes");
          if not (accepts cwd runs (List.rev !log) final) then
            failwith "cwd observation or rename progress mismatched the model";
          unlink name)

let () =
  if Array.length Sys.argv <> 2 then (prerr_endline "usage: observe-cwd EMPTY_PRIVATE_DIR"; exit 2);
  let root = realpath Sys.argv.(1) in
  let accepted = [Observed root; Moved] in
  if not (accepts root 1 accepted true) || accepts root 1 accepted false ||
     accepts root 0 [] false || accepts root 1 [Observed root] false ||
     accepts root 1 [Observed (root ^ "/wrong"); Moved] true then
    failwith "cwd oracle failed its positive or negative controls";
  let initial = getcwd () in
  chdir root;
  Fun.protect ~finally:(fun () -> chdir initial) (fun () ->
    if Sys.readdir "." <> [||] then failwith "cwd fixture directory is not empty";
    let fd = openfile name_a [O_WRONLY; O_CREAT; O_EXCL; O_CLOEXEC] 0o600 in
    Fun.protect ~finally:(fun () -> close fd) (fun () ->
      if single_write_substring fd payload 0 (String.length payload) <> String.length payload then
        failwith "short fixture write");
    observe root);
  Printf.printf "generic/028 companion: %d checked getcwd calls and successful same-parent renames\n" runs
