(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
let () =
  match Array.to_list Sys.argv with
  | [_; ("56" | "57" | "59" | "90" | "98" as row)] ->
      let image = Data_recovery.expected (int_of_string row) in
      let bytes = Bytes.create (image.Data_recovery.eof) in
      (try really_input stdin bytes 0 (Bytes.length bytes) with End_of_file -> exit 1);
      if not (Data_recovery.image_at image 0 (List.init (Bytes.length bytes) (fun i -> Char.code (Bytes.get bytes i)))) then exit 1;
      (match input_char stdin with exception End_of_file -> () | _ -> exit 1)
  | _ -> invalid_arg "expected row 56, 57, 59, 90, or 98"
