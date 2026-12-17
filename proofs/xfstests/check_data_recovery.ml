(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
let () =
  let image = match Array.to_list Sys.argv with
    | [_; ("56" | "57" | "59" | "90" | "98" as row)] ->
        Data_recovery.expected (int_of_string row)
    | [_; "101-foo"] -> Data_recovery.regrowth_fixture false
    | [_; "101-bar"] -> Data_recovery.regrowth_fixture true
    | _ -> invalid_arg "expected row 56, 57, 59, 90, 98, 101-foo, or 101-bar"
  in
  let bytes = Bytes.create (image.Data_recovery.eof) in
  (try really_input stdin bytes 0 (Bytes.length bytes) with End_of_file -> exit 1);
  if not (Data_recovery.image_at image 0 (List.init (Bytes.length bytes) (fun i -> Char.code (Bytes.get bytes i)))) then exit 1;
  (match input_char stdin with exception End_of_file -> () | _ -> exit 1)
