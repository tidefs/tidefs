(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Snapshot_overflow

let test () =
  let defaults = {prefix = Completed; prefix_bytes_match = true;
    overflow = IoError; invalid_after_overflow = true; later_read = IoError;
    origin_bytes_match = true; no_kernel_warning = true} in
  assert (write 4 2 (Active 0) = (Active 2, Completed));
  assert (write 4 2 (Active 2) = (Active 4, Completed));
  assert (write 4 3 (Active 2) = (Invalid, IoError));
  assert (write 4 0 Invalid = (Invalid, IoError) && read Invalid = IoError);
  assert (accepts defaults);
  List.iter (fun o -> assert (not (accepts o))) [
    {defaults with prefix = IoError}; {defaults with prefix_bytes_match = false};
    {defaults with overflow = Completed}; {defaults with invalid_after_overflow = false};
    {defaults with later_read = Completed}; {defaults with origin_bytes_match = false};
    {defaults with no_kernel_warning = false}];
  print_endline "generic/081: admitted copy prefix, invalid snapshot, EIO and origin isolation"

let result = function "ok" -> Completed | "eio" -> IoError | _ -> invalid_arg "I/O result"

let () = match Array.to_list Sys.argv with
  | [_] -> test ()
  | [_; "trace"] ->
      (match String.split_on_char ' ' (read_line ()) with
      | [a; b; c; d; e; f; g] ->
          let obs = {prefix = result a; prefix_bytes_match = bool_of_string b;
            overflow = result c; invalid_after_overflow = bool_of_string d;
            later_read = result e; origin_bytes_match = bool_of_string f;
            no_kernel_warning = bool_of_string g} in
          (match read_line () with _ -> failwith "extra records" | exception End_of_file -> ());
          if not (accepts obs) then exit 1
      | _ -> failwith "malformed snapshot observation")
  | _ -> invalid_arg "expected trace"
