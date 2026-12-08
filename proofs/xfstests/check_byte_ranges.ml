(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Byte_range_image

let number s =
  let n = int_of_string s in
  if n < 0 || n > 1024 * 1024 then failwith "number outside fixture bounds";
  n

let operation line = match String.split_on_char ' ' line with
  | ["write"; off; len; byte] ->
      let b = number byte in
      if b > 255 then failwith "not a byte";
      WriteRun (number off, number len, b)
  | ["collapse"; off; len] -> Collapse (number off, number len)
  | ["zero"; off; len] -> ZeroKeep (number off, number len)
  | _ -> failwith ("unknown operation: " ^ line)

let () =
  let rec history n rev = match input_line stdin with
    | line when n < 64 -> history (n + 1) (operation line :: rev)
    | _ -> failwith "history exceeds fixture bounds"
    | exception End_of_file -> List.rev rev
  in
  match expected (history 0 []) with
  | None -> failwith "inadmissible byte-range history"
  | Some f ->
      set_binary_mode_out stdout true;
      output_bytes stdout (Bytes.init f.eof (fun i -> match read f i with
        | Some b -> Char.chr b
        | None -> failwith "internal EOF mismatch"))
