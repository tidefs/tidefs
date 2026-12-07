(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Tmpfile
let bytes = List.init 4096 (fun k -> k mod 251)
let image = function None -> "absent" | Some [] -> "empty"
  | Some b when b = bytes -> "payload" | Some _ -> failwith "unrepresentable image"
let op = function OpenRW -> "open-rw" | OpenRO -> "open-ro" | Write _ -> "write"
  | Read -> "read" | Publish -> "publish" | Close -> "close" | Unlink -> "unlink"
let result = function Done -> "ok" | Count n -> string_of_int n | Data b -> image (Some b)
  | Invalid -> "EINVAL" | Unsupported -> "EOPNOTSUPP" | Exists -> "EEXIST"
  | Missing -> "ENOENT" | BadFD -> "EBADF"
let () =
  let ops = row bytes in match run true None ops with
  | None -> failwith "row exceeds tmpfile profile"
  | Some observations -> List.iter2 (fun action obs ->
      Printf.printf "%s %s %s %s %s\n" (op action) (result obs.result)
        (image obs.descriptor) (image obs.named) (match obs.nlinks with None -> "-" | Some n -> string_of_int n)) ops observations
