(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Member_read

let natural text =
  let n = int_of_string text in
  if n < 0 then failwith "negative trace field";
  n

let rec get_trace input acc =
  match input_line input with
  | line ->
      let op = match String.split_on_char ' ' line with
        | ["read"; count] -> RawRead (natural count)
        | ["eof"] -> RawEOF
        | ["publish"; generation] -> Publish (natural generation)
        | ["reopen"] -> Reopen
        | _ -> failwith "invalid scan event"
      in get_trace input (op :: acc)
  | exception End_of_file -> List.rev acc

let verify capacity size events image =
  match verdict capacity events with
  | None -> failwith "invalid scan/publish/reopen trace"
  | Some generation ->
      if in_channel_length image <> size then failwith "wrong reopened EOF";
      for offset = 0 to size - 1 do
        if Some (input_byte image) <> expected size generation offset then
          failwith (Printf.sprintf "wrong reopened byte at %d" offset)
      done;
      if (try ignore (input_byte image); true with End_of_file -> false) then
        failwith "unexpected data past EOF"

let with_input path f =
  let input = open_in_bin path in
  Fun.protect ~finally:(fun () -> close_in input) (fun () -> f input)

let test () =
  let ok = [RawRead 1; Publish 1; RawRead 3; RawEOF; Publish 2; Reopen] in
  assert (verdict 4 ok = Some 2);
  List.iter (fun trace -> assert (verdict 4 trace = None)) [
    [RawRead 3; Publish 1; RawEOF; Reopen];
    [RawRead 1; Publish 1; RawRead 4; RawEOF; Reopen];
    [Publish 1; RawRead 4; RawEOF; Reopen];
    [RawRead 4; Publish 1; RawEOF; Reopen];
    [RawRead 4; RawEOF; Publish 1; Reopen];
    [RawRead 1; Publish 2; RawRead 3; RawEOF; Reopen];
    [RawRead 1; Publish 1; Reopen; RawRead 3; RawEOF];
    ok @ [Publish 3];
  ];
  let path = Filename.temp_file "member-read" ".bin" in
  Fun.protect ~finally:(fun () -> Sys.remove path) (fun () ->
    let write data =
      let out = open_out_bin path in
      Fun.protect ~finally:(fun () -> close_out out) (fun () -> output_string out data)
    in
    let check () = with_input path (verify 4 2 ok) in
    let rejects data = write data; try check (); false with Failure _ -> true in
    write ":;"; check ();
    assert (rejects ":" && rejects ":;;" && rejects "\029\030"))

let () = match Array.to_list Sys.argv with
  | [_] -> test (); print_endline "generic/076: complete raw scan, overlapping publish and exact replay; false completion rejected"
  | [_; capacity; bytes; trace; image] ->
      let events = with_input trace (fun input -> get_trace input []) in
      with_input image (verify (natural capacity) (natural bytes) events)
  | _ -> failwith "expected raw capacity, file size, trace and reopened file"
