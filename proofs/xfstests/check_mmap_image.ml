(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Mmap_image

let number s =
  let n = int_of_string s in
  if n < 0 || n > 16 * 1024 * 1024 then failwith "number outside fixture bounds";
  n

let byte s =
  let n = number s in
  if n > 255 then failwith "not a byte";
  n

let command line = match String.split_on_char ' ' line with
  | ["resize"; n] -> Resize (number n)
  | ["write"; off; n; b] -> Write (number off, number n, byte b)
  | ["map"; n] -> Map (number n)
  | ["remap"; n] -> Remap (number n)
  | ["mwrite"; off; n; b] -> MappedWrite (number off, number n, byte b)
  | ["flush"; n] -> Flush (number n)
  | ["unmap"] -> Unmap
  | ["close"] -> Close
  | _ -> failwith ("unknown operation: " ^ line)

let () =
  set_binary_mode_out stdout true;
  let rec history n rev =
    match input_line stdin with
    | line when n < 128 -> history (n + 1) (command line :: rev)
    | _ -> failwith "history exceeds fixture bounds"
    | exception End_of_file ->
        match rev with
        | Close :: rest when not (List.mem Close rest) -> List.rev rev
        | _ -> failwith "expected a single closing operation at the end"
  in
  match expected (history 0 []) with
  | None -> failwith "inadmissible mmap/truncate history"
  | Some f ->
      let image = Bytes.init f.eof (fun i -> match read f i with
        | Some b -> Char.chr b
        | None -> failwith "internal EOF mismatch") in
      output_bytes stdout image
