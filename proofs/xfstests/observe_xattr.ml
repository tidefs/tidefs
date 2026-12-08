(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
open Unix
open Xattr_oracle

external set : file_descr -> string -> string -> unit = "tidefs_fsetxattr"
external get : file_descr -> string -> string = "tidefs_fgetxattr"
external remove : file_descr -> string -> unit = "tidefs_fremovexattr"
external list : file_descr -> string = "tidefs_flistxattr"
external enodata : unit -> int = "tidefs_xattr_missing"

let name i = match i with
  | 0 -> "user.fish" | 1 -> "user.snrub" | 2 -> "user.long_attr"
  | n -> Printf.sprintf "user.attribute_%d" (n - 3)

let bytes = function
  | Fish -> "fish\n" | Fish3 -> "fish3\n" | Fish2 -> "fish2\n"
  | Numbered i -> Printf.sprintf "value_%d" i
  | Zeroes len -> String.make len '\000'

let user_names buf =
  match List.rev (String.split_on_char '\000' buf) with
  | "" :: names when List.for_all ((<>) "") names ->
      names |> List.filter (String.starts_with ~prefix:"user.") |> List.sort String.compare
  | _ -> failwith "malformed xattr name list"

let check fd phase expected =
  let attrs = List.map (fun (i, v) -> (name i, bytes (Option.get v))) expected in
  if user_names (list fd) <> List.sort String.compare (List.map fst attrs) then
    failwith (phase ^ ": wrong name set");
  List.iter (fun (key, want) ->
    if get fd key <> want then failwith (phase ^ ": wrong bytes for " ^ key)) attrs

let expect errno description action =
  match action () with
  | _ -> failwith (description ^ ": unexpectedly succeeded")
  | exception Unix_error (got, _, _) when got = errno -> ()

let observe fd count long =
  let one i value = set fd (name i) (bytes value) in
  match snapshots count long with
  | [empty; fish; replaced; second; anchor; full; drained; big; final] ->
      check fd "empty" empty;
      expect (EUNKNOWNERR (enodata ())) "get missing" (fun () -> get fd "user.nonexistant");
      one 0 Fish; check fd "insert" fish;
      one 0 Fish3; check fd "replace" replaced;
      one 1 Fish2; check fd "separate key" second;
      remove fd (name 0); check fd "remove" anchor;
      for i = 0 to count - 1 do one (i + 3) (Numbered i) done;
      check fd "batch inserted" full;
      for i = 0 to count - 1 do remove fd (name (i + 3)) done;
      check fd "batch removed" drained;
      one 2 (Zeroes long); check fd "long value" big;
      remove fd (name 2); check fd "long value removed" final;
      let invalid = "user." ^ String.make 300 'X' in
      expect ERANGE "set long name" (fun () -> set fd invalid "fish");
      check fd "after refused set" final;
      expect ERANGE "get long name" (fun () -> get fd invalid);
      check fd "after refused get" final;
      expect ERANGE "remove long name" (fun () -> remove fd invalid);
      check fd "after refused remove" final
  | _ -> failwith "incomplete model schedule"

let () =
  let root, count, long = match Array.to_list Sys.argv with
    | [_; root] -> root, 16, 1024
    | [_; root; "--fuse-profile"] -> root, 1000, 65536
    | _ -> Printf.eprintf "usage: observe-xattr DIR [--fuse-profile]\n"; exit 2 in
  let path = Filename.concat root "xattr-control" in
  let fd = openfile path [O_RDWR; O_CREAT; O_EXCL; O_CLOEXEC] 0o600 in
  Fun.protect ~finally:(fun () -> close fd) (fun () -> observe fd count long);
  unlink path;
  Printf.printf "xattr companion: %d numbered values, %d zero bytes, and exact refusal checks\n" count long
