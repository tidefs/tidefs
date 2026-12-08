(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Insert_range

let numbers xs = String.concat "," (List.map string_of_int xs)
let operation = function
  | Write (start, width) -> Printf.sprintf "w:%d:%d" start width
  | Reserve (start, width) -> Printf.sprintf "a:%d:%d" start width
  | Punch (start, width) -> Printf.sprintf "p:%d:%d" start width
  | Sync -> "s"

let () =
  match Array.to_list Sys.argv with
  | [_; variant] ->
      let keep, sync = match variant with
        | "058" -> false,true | "060" -> false,false
        | "061" -> true,true | "063" -> true,false
        | _ -> invalid_arg "unknown pinned insertion variant" in
      schedule keep sync |> List.iter (fun {fresh=reset; operations=ops; start=off; width=len; before_image=before; after_image=after} ->
        assert (attempt false off len before = (false,before));
        assert (attempt true off len before = (true,after));
        Printf.printf "%b\t%s\t%d\t%d\t%s\t%s\n" reset
          (String.concat "," (List.map operation ops)) off len (numbers before) (numbers after))
  | _ -> invalid_arg "expected one pinned insertion variant"
