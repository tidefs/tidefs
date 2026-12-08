(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Xattr_restore

let hex bytes = String.concat "" (List.map (Printf.sprintf "%02x") bytes)
let kind = function
  | Regular -> "file" | Directory -> "dir" | Symlink -> "link"
  | Block -> "block" | Character -> "char" | Fifo -> "fifo"
let status = function None -> "ok" | Some Denied -> "denied" | _ -> failwith "unexpected status"
let cell = function None -> "-" | Some value -> hex value

let () =
  match Array.to_list Sys.argv with
  | [_; "steps"] ->
      List.iter (fun (path, ty) ->
          List.iter (fun (ns, prefix, initial) ->
              List.iter2 (fun (k, op) (result, state) ->
                  let verb, value = match op with
                    | SetValue (Upsert, bytes) -> "set", hex bytes
                    | Remove -> "remove", "-"
                    | _ -> failwith "unexpected edit" in
                  Printf.printf "%s\t%s\t%s\t%d\t%s\t%s\t%s\t%s\n"
                    path (kind ty) prefix k verb value (status result)
                    (String.concat "," (List.map cell state)))
                steps (snapshots ty ns initial steps))
            [User, "user", vacant;
             Trusted, "trusted", (fun k -> if k < 3 then final_inode ty k else None)])
        fixture
  | [_; (("physical" | "logical" | "restored" | "restored-logical") as receipt)] ->
      let follow = receipt = "logical" || receipt = "restored-logical" in
      let source = if receipt = "restored" || receipt = "restored-logical" then rebuilt else tree in
      List.iter (fun ((path, name), data) -> Printf.printf "%s\t%s\t%s\n" path name (hex data))
        (view follow source)
  | _ -> failwith "expected steps, physical, logical, restored or restored-logical"
