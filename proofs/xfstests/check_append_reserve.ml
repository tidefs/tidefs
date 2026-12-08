(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Append_reserve

let check condition message = if not condition then failwith message

(* Consume exactly the modelled number of records, then require EOF. Do not
   trust an early EOF (the pinned reader does), or retain the full file in RAM. *)
let check_records path count =
  let input = open_in_bin path in
  Fun.protect ~finally:(fun () -> close_in input) (fun () ->
    let buffer = Bytes.create (512 * 4) in
    let rec loop start =
      if start < count then begin
        let n = min 512 (count - start) in
        really_input input buffer 0 (n * 4);
        let observed = List.init n (fun i -> Int32.to_int (Bytes.get_int32_ne buffer (i * 4))) in
        check (sequence_from start n observed) (Printf.sprintf "%s: invalid record in chunk at %d" path start);
        loop (start + n)
      end else
        check ((try Some (input_byte input) with End_of_file -> None) = None) (path ^ ": unexpected bytes after final record")
    in
    try loop 0 with End_of_file -> failwith (path ^ ": short record stream"))

let check_reservation path initial intermediate final =
  check ([initial; intermediate; final] = eof_stages) (path ^ ": unexpected EOF stages");
  let input = open_in_bin path in
  Fun.protect ~finally:(fun () -> close_in input) (fun () ->
    for i = 0 to final - 1 do
      let observed = try Some (input_byte input) with End_of_file -> None in
      if observed <> bytes_071 i then
        failwith (Printf.sprintf "%s: invalid reservation image byte %d" path i)
    done;
    check ((try Some (input_byte input) with End_of_file -> None) = bytes_071 final)
      (path ^ ": unexpected bytes after reservation image"))

let test_record_file () =
  let path = Filename.temp_file "append-record" ".bin" in
  Fun.protect ~finally:(fun () -> Sys.remove path) (fun () ->
    let write data =
      let output = open_out_bin path in
      Fun.protect ~finally:(fun () -> close_out output) (fun () -> output_string output data)
    in
    let rejects data =
      write data;
      try check_records path 1; false with Failure _ -> true
    in
    write "\000\000\000\000";
    check_records path 1;
    assert (rejects "");
    assert (rejects "\000\000\000");
    assert (rejects "\000\000\000\000\000");
    assert (rejects "\001\000\000\000"))

let () = match Array.to_list Sys.argv with
  | [_] ->
      test_record_file ();
      assert (writer_counts = [1;20;300;40000;3000000;12345]);
      assert (sequence_from 40 4 [40;41;42;43]);
      assert (not (sequence_from 40 4 [40;41;42]));
      assert (not (sequence_from 40 4 [40;41;42;43;44]));
      assert (not (sequence_from 40 4 [40;42;41;43]));
      assert (eof_stages = [0;262144;524288]);
      assert (List.map bytes_071 [0;262143;262144;524287;524288] =
              [Some 170;Some 170;Some 0;Some 0;None]);
      print_endline "generic/069 and generic/071: append stream and reservation image checks pass"
  | [_; "records"; path; count] ->
      let count = int_of_string count in
      check (List.mem count writer_counts) "unexpected writer count";
      check_records path count
  | [_; "reservation"; path; initial; intermediate; final] ->
      check_reservation path (int_of_string initial) (int_of_string intermediate) (int_of_string final)
  | _ -> failwith "expected records PATH COUNT or reservation PATH KEPT WRITTEN GROWN"
