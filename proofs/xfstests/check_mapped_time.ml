(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Mapped_time

let view = function
  | [ino; size; mtime; ctime; image] -> { identity = ino; size; mtime; ctime; image }
  | _ -> failwith "expected inode, size, mtime, ctime, and image tag"

let test () =
  let a = view [12; 4096; 10; 11; 1] in
  let b = {a with mtime = 12; ctime = 12; image = 2} in
  assert (eligibility true a a b && eligibility false a a a);
  assert (not (eligibility true a {a with mtime = 11} b));
  assert (not (eligibility true a a {b with mtime = 10}));
  assert (not (eligibility true a a {b with ctime = 11}));
  assert (not (eligibility true a a {b with image = 1}));
  assert (not (eligibility true a a {b with identity = 13}));
  assert (not (eligibility true a a {b with size = 0}));
  assert (not (eligibility false a a {a with ctime = 12}));
  assert (not (eligibility false a a {a with image = 0}));
  print_endline "generic/080: mapped-write timestamps, exact images, and unchanged refusal"

let read_view () =
  let parts = String.split_on_char ' ' (read_line ()) |> List.map int_of_string in
  if List.exists (fun n -> n < 0) parts then failwith "negative observation";
  view parts

let () = match Array.to_list Sys.argv with
  | [_] -> test ()
  | [_; mapped] ->
      let a = read_view () in
      let r = read_view () in
      let b = read_view () in
      (match read_line () with _ -> failwith "extra observation" | exception End_of_file -> ());
      if not (eligibility (bool_of_string mapped) a r b) then failwith "timestamp observation does not match model"
  | _ -> failwith "expected mapping admission"
