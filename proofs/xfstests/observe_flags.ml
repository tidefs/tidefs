(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Inode_flags
open Unix

external get_flags : file_descr -> int = "tidefs_flags_get"
external set_flags : file_descr -> int -> int = "tidefs_flags_set"

let bits = function Ordinary -> 0 | Immutable -> 0x10 | AppendOnly -> 0x20
let bytes s = List.init (String.length s) (fun i -> Char.code s.[i])
let with_fd path mode f =
  let fd = openfile path mode 0o600 in
  Fun.protect ~finally:(fun () -> close fd) (fun () -> f fd)

let observe supports root =
  let path = Filename.concat root "flags-witness" in
  let live = ref {protection = Ordinary; bytes = []; linked = true} in
  let write fd s =
    if write_substring fd s 0 (String.length s) <> String.length s then failwith "short write"
  in
  let setup = "before-flag" and extra = "-appended" and replacement = "XXXXXXXXXXX" in
  with_fd path [O_WRONLY; O_CREAT; O_EXCL] (fun fd -> write fd setup);
  live := {!live with bytes = bytes setup};
  let initial = lstat path in
  with_fd path [O_RDONLY] (fun control ->
    let original = get_flags control in
    let base = max 0 original land (lnot 0x30) in
    let mutate flags s = with_fd path flags (fun fd -> write fd s) in
    let status f = try f (); Applied with Unix_error (EPERM, _, _) -> Denied in
    let perform op = match op with
      | Get -> let n = get_flags control in
          if n = -95 then Unsupported else if n < 0 then failwith ("GETFLAGS errno " ^ string_of_int (-n))
          else Observed (match n land 0x30 with 0 -> Ordinary | 0x10 -> Immutable | 0x20 -> AppendOnly
                          | _ -> failwith "unexpected flags")
      | SetProtection f -> (match set_flags control (base lor bits f) with
          | 0 -> Applied | -95 -> Unsupported | n -> failwith ("SETFLAGS errno " ^ string_of_int (-n)))
      | Overwrite _ -> status (fun () -> mutate [O_WRONLY] replacement)
      | Append _ -> status (fun () -> mutate [O_WRONLY; O_APPEND] extra)
      | Truncate -> status (fun () -> truncate path 0)
      | Unlink -> status (fun () -> unlink path) in
    let check op =
      let expected, after = step supports !live op in
      if perform op <> expected then failwith "wrong operation result for flag profile";
      if after.linked then (
        let attrs = lstat path in
        if attrs.st_ino <> initial.st_ino || attrs.st_dev <> initial.st_dev ||
           attrs.st_perm <> initial.st_perm || attrs.st_nlink <> initial.st_nlink then failwith "inode or mode changed";
        let input = open_in_bin path in
        let actual = Fun.protect ~finally:(fun () -> close_in input)
          (fun () -> bytes (really_input_string input (in_channel_length input))) in
        if actual <> after.bytes then failwith "wrong image after flag operation"
      ) else if Sys.file_exists path then failwith "unlinked name remains";
      live := after in
    Fun.protect ~finally:(fun () ->
      if Sys.file_exists path then (if supports && set_flags control original <> 0 then failwith "flag cleanup failed"; unlink path))
      (fun () ->
        check Get;
        List.iter (fun f ->
          check (SetProtection f); check Get;
          if supports then (check (Overwrite (bytes replacement)); check (Append (bytes extra)); check Truncate; check Unlink))
          [Immutable; AppendOnly];
        check (SetProtection Ordinary); check (Append (bytes extra)); check Unlink));
  Printf.printf "079: flags_supported=%b, operation receipts and exact file images matched\n" supports

let self_test () =
  let original = {protection = Ordinary; bytes = [1; 0; 2]; linked = true} in
  assert (step false original (SetProtection Immutable) = (Unsupported, original));
  let _, immutable = step true original (SetProtection Immutable) in
  assert (step true immutable (Append [3]) = (Denied, immutable));
  assert (step true immutable Unlink = (Denied, immutable));
  let _, append = step true original (SetProtection AppendOnly) in
  assert (step true append Truncate = (Denied, append));
  assert (step true append (Append [3]) = (Applied, {append with bytes = [1; 0; 2; 3]}));
  print_endline "generic/079: unsupported flags, immutable refusal, and append-only prefix checks"

let () = match Array.to_list Sys.argv with
  | [_; "--self-test"] -> self_test ()
  | [_; supports; root] -> observe (bool_of_string supports) root
  | _ -> failwith "expected flag admission and disposable mounted directory"
